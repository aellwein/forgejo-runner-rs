// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reports the state, the log and the summaries of one task to the server.

mod summaries;

use std::{
    collections::BTreeMap,
    mem,
    time::{Duration, SystemTime},
};

use reqwest::StatusCode;
use thiserror::Error;
use tokio::{sync::watch, time};
use tracing::warn;

use crate::{
    client::{Client, ClientError},
    mask::Masker,
    proto::runner::{
        LogRow, Result as TaskResult, StepState, TaskState, UpdateLogRequest,
        UpdateStepSummaryRequest, UpdateTaskRequest, UpdateTaskResponse,
    },
};

use self::summaries::Summaries;

const ATTEMPTS: u32 = 10;
const LONGEST_DELAY: Duration = Duration::from_secs(30);
/// The most lines sent in one call.
const BATCH: usize = 1000;

/// How a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failure,
    Cancelled,
    Skipped,
}

impl From<Outcome> for TaskResult {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Success => Self::Success,
            Outcome::Failure => Self::Failure,
            Outcome::Cancelled => Self::Cancelled,
            Outcome::Skipped => Self::Skipped,
        }
    }
}

#[derive(Debug, Error)]
pub enum ReportError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("the server acknowledged line {ack}, outside of the lines {first} to {last} just sent")]
    Ack { ack: i64, first: i64, last: i64 },
    #[error("the server takes no more log lines")]
    Stalled,
}

impl ReportError {
    fn is_transient(&self) -> bool {
        match self {
            Self::Client(error) => error.is_transient(),
            Self::Stalled => true,
            Self::Ack { .. } => false,
        }
    }
}

/// The log and the state of one task. Lines stay here until the server acknowledges them.
#[derive(Debug)]
pub struct Reporter<'a> {
    client: &'a Client,
    task_id: i64,
    started_at: SystemTime,
    /// The index of the first line in `pending`.
    offset: i64,
    pending: Vec<LogRow>,
    /// Whether the server has the whole log and was told that there is no more.
    log_closed: bool,
    steps: Vec<StepState>,
    summaries: Summaries,
    masker: Masker,
    outputs: BTreeMap<String, String>,
    retry_delay: Duration,
    /// Turns true when the runner cancels the task itself.
    stop: Option<watch::Receiver<bool>>,
    /// Whether the log says so.
    said_stopping: bool,
}

impl<'a> Reporter<'a> {
    #[must_use]
    pub fn new(client: &'a Client, task_id: i64, retry_delay: Duration) -> Self {
        Self {
            client,
            task_id,
            started_at: SystemTime::now(),
            offset: 0,
            pending: Vec::new(),
            log_closed: false,
            steps: Vec::new(),
            summaries: Summaries::default(),
            masker: Masker::default(),
            outputs: BTreeMap::new(),
            retry_delay,
            stop: None,
            said_stopping: false,
        }
    }

    /// Cancels the task once `stop` turns true, as if the server asked for it.
    pub fn cancel_on(&mut self, stop: watch::Receiver<bool>) {
        self.stop = Some(stop);
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.pending.push(LogRow {
            time: Some(SystemTime::now().into()),
            content: self.masker.mask(line.into()),
        });
    }

    /// Adds Markdown to the summary of the step `index`.
    pub fn summarize(&mut self, index: usize, text: &str) {
        let text = self.masker.mask(text.to_owned());
        let step = i64::try_from(index).unwrap_or(i64::MAX);
        if !self.summaries.add(step, &text) {
            self.log("The summary of the step is cut off at 1 MiB.");
        }
    }

    /// Keeps `secret` out of the lines logged from now on.
    pub fn mask(&mut self, secret: &str) {
        self.masker.add(secret);
    }

    #[must_use]
    pub fn finds_secret_in(&self, text: &str) -> bool {
        self.masker.finds_secret_in(text)
    }

    /// The outputs of the job, sent with its result.
    pub fn set_outputs(&mut self, outputs: BTreeMap<String, String>) {
        self.outputs = outputs;
    }

    /// Sets the number of steps of the job, none of which has run.
    pub fn plan(&mut self, steps: usize) {
        self.steps = (0..)
            .take(steps)
            .map(|id| StepState {
                id,
                ..StepState::default()
            })
            .collect();
    }

    /// Lines logged from now on belong to the step `index`.
    pub fn start_step(&mut self, index: usize) {
        let next_line = self.next_line();
        if let Some(step) = self.steps.get_mut(index) {
            step.started_at = Some(SystemTime::now().into());
            step.log_index = next_line;
        }
    }

    pub fn end_step(&mut self, index: usize, outcome: Outcome) {
        let next_line = self.next_line();
        if let Some(step) = self.steps.get_mut(index) {
            step.result = TaskResult::from(outcome).into();
            step.stopped_at = Some(SystemTime::now().into());
            step.log_length = next_line - step.log_index;
        }
    }

    /// Marks a step that does not run, because the job ended with `outcome` before it.
    pub fn skip_step(&mut self, index: usize, outcome: Outcome) {
        if let Some(step) = self.steps.get_mut(index) {
            step.result = match outcome {
                Outcome::Cancelled => TaskResult::Cancelled,
                Outcome::Success | Outcome::Failure | Outcome::Skipped => TaskResult::Skipped,
            }
            .into();
        }
    }

    fn next_line(&self) -> i64 {
        self.offset
            .saturating_add_unsigned(self.pending.len() as u64)
    }

    /// Sends new lines and the state of the running task. Tells whether the task is to stop,
    /// because the server or the runner wants it.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the report, unless the runner cancels
    /// the task.
    pub async fn sync(&mut self) -> Result<bool, ReportError> {
        let stopping = self.stop.as_ref().is_some_and(|stop| *stop.borrow());
        if stopping && !mem::replace(&mut self.said_stopping, true) {
            self.log("The runner is stopping, so the job is cancelled.");
        }
        let reported = self.send().await;
        if !stopping {
            return reported;
        }
        // The task stops, whether or not the server hears of it just now.
        if let Err(error) = reported {
            warn!(task = self.task_id, %error, "cannot report the task");
        }
        Ok(true)
    }

    /// Sends what is new, and tells whether the server wants the task to stop.
    async fn send(&mut self) -> Result<bool, ReportError> {
        // All of them: what waits for the next report shows late.
        while !self.pending.is_empty() {
            let sent = self.pending.len();
            self.send_log(false).await?;
            // The server takes no lines just now.
            if self.pending.len() == sent {
                break;
            }
        }
        let response = self.update_task(None).await?;
        self.send_summaries().await;
        let result = response.state.map(|state| state.result());
        Ok(matches!(
            result,
            Some(TaskResult::Cancelled | TaskResult::Failure)
        ))
    }

    /// Sends the summaries that changed. They are not worth failing the task, so what cannot be
    /// sent is tried again with the next report.
    async fn send_summaries(&mut self) {
        let summaries = self.summaries.unsent();
        if summaries.is_empty() {
            return;
        }
        let request = UpdateStepSummaryRequest {
            task_id: self.task_id,
            summaries,
        };
        match self.client.update_step_summary(&request).await {
            Ok(_) => self.summaries.sent(),
            // The server is older than summaries.
            Err(ClientError::Server {
                status: StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED,
                ..
            }) => {
                self.log("This Forgejo instance does not show summaries of steps.");
                self.summaries.clear();
            }
            Err(error) => warn!(task = self.task_id, %error, "cannot send the summaries"),
        }
    }

    /// The steps as the server is told them. It shows as many lines of a running step as it is
    /// told of.
    fn reported_steps(&self) -> Vec<StepState> {
        let next_line = self.next_line();
        let mut steps = self.steps.clone();
        for step in &mut steps {
            if step.started_at.is_some() && step.stopped_at.is_none() {
                step.log_length = next_line - step.log_index;
            }
        }
        steps
    }

    async fn update_task(
        &self,
        outcome: Option<Outcome>,
    ) -> Result<UpdateTaskResponse, ClientError> {
        let result = outcome.map_or(TaskResult::Unspecified, TaskResult::from);
        let request = UpdateTaskRequest {
            state: Some(TaskState {
                id: self.task_id,
                result: result.into(),
                started_at: Some(self.started_at.into()),
                stopped_at: outcome.map(|_| SystemTime::now().into()),
                steps: self.reported_steps(),
            }),
            outputs: outcome
                .map(|_| self.outputs.clone().into_iter().collect())
                .unwrap_or_default(),
        };
        self.client.update_task(&request).await
    }

    /// Sends the rest of the log and then the outcome, retrying while the server is unreachable.
    ///
    /// # Errors
    ///
    /// Fails if the server refuses the report or stays unreachable.
    pub async fn finish(mut self, outcome: Outcome) -> Result<(), ReportError> {
        let mut delay = self.retry_delay;
        let mut attempt = 1;
        loop {
            match self.try_finish(outcome).await {
                Err(error) if error.is_transient() && attempt < ATTEMPTS => {
                    warn!(task = self.task_id, %error, "cannot report the task, retrying");
                    time::sleep(delay).await;
                    delay = (delay * 2).min(LONGEST_DELAY);
                    attempt += 1;
                }
                result => return result,
            }
        }
    }

    /// The log goes first: the server takes no more lines once the task has a result.
    async fn try_finish(&mut self, outcome: Outcome) -> Result<(), ReportError> {
        // Before the log, which may have something to say about them.
        self.send_summaries().await;
        // A retry of the result must not send to the log again: the server has closed it.
        while !self.log_closed {
            let sent = self.pending.len();
            self.send_log(true).await?;
            self.log_closed = self.pending.is_empty();
            if !self.log_closed && self.pending.len() == sent {
                return Err(ReportError::Stalled);
            }
        }
        self.update_task(Some(outcome)).await?;
        Ok(())
    }

    async fn send_log(&mut self, last: bool) -> Result<(), ReportError> {
        let rows: Vec<LogRow> = self.pending.iter().take(BATCH).cloned().collect();
        let no_more = last && rows.len() == self.pending.len();
        let request = UpdateLogRequest {
            task_id: self.task_id,
            index: self.offset,
            rows,
            no_more,
        };
        let ack = self.client.update_log(&request).await?.ack_index;
        let taken = ack
            .checked_sub(self.offset)
            .and_then(|taken| usize::try_from(taken).ok())
            .filter(|taken| *taken <= self.pending.len())
            .ok_or_else(|| ReportError::Ack {
                ack,
                first: self.offset,
                last: self
                    .offset
                    .saturating_add_unsigned(self.pending.len() as u64),
            })?;
        self.pending.drain(..taken);
        self.offset = ack;
        Ok(())
    }
}
