//! Reports the state and the log of one task to the server.

use std::time::{Duration, SystemTime};

use thiserror::Error;
use tracing::warn;

use crate::{
    client::{Client, ClientError},
    proto::runner::{
        LogRow, StepState, TaskState, UpdateLogRequest, UpdateTaskRequest, UpdateTaskResponse,
    },
};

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
}

impl From<Outcome> for crate::proto::runner::Result {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Success => Self::Success,
            Outcome::Failure => Self::Failure,
            Outcome::Cancelled => Self::Cancelled,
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
    retry_delay: Duration,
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
            retry_delay,
        }
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.pending.push(LogRow {
            time: Some(SystemTime::now().into()),
            content: line.into(),
        });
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
            step.result = crate::proto::runner::Result::from(outcome).into();
            step.stopped_at = Some(SystemTime::now().into());
            step.log_length = next_line - step.log_index;
        }
    }

    /// Marks a step that does not run, because the job ended with `outcome` before it.
    pub fn skip_step(&mut self, index: usize, outcome: Outcome) {
        if let Some(step) = self.steps.get_mut(index) {
            step.result = match outcome {
                Outcome::Cancelled => crate::proto::runner::Result::Cancelled,
                Outcome::Success | Outcome::Failure => crate::proto::runner::Result::Skipped,
            }
            .into();
        }
    }

    fn next_line(&self) -> i64 {
        self.offset
            .saturating_add_unsigned(self.pending.len() as u64)
    }

    /// Sends new lines and the state of the running task. Tells whether the server wants the
    /// task to stop.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the report.
    pub async fn sync(&mut self) -> Result<bool, ReportError> {
        if !self.pending.is_empty() {
            self.send_log(false).await?;
        }
        let response = self.update_task(None).await?;
        let result = response.state.map(|state| state.result());
        Ok(matches!(
            result,
            Some(crate::proto::runner::Result::Cancelled | crate::proto::runner::Result::Failure)
        ))
    }

    async fn update_task(
        &self,
        outcome: Option<Outcome>,
    ) -> Result<UpdateTaskResponse, ClientError> {
        let result = outcome.map_or(
            crate::proto::runner::Result::Unspecified,
            crate::proto::runner::Result::from,
        );
        let request = UpdateTaskRequest {
            state: Some(TaskState {
                id: self.task_id,
                result: result.into(),
                started_at: Some(self.started_at.into()),
                stopped_at: outcome.map(|_| SystemTime::now().into()),
                steps: self.steps.clone(),
            }),
            outputs: Default::default(),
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
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(LONGEST_DELAY);
                    attempt += 1;
                }
                result => return result,
            }
        }
    }

    /// The log goes first: the server takes no more lines once the task has a result.
    async fn try_finish(&mut self, outcome: Outcome) -> Result<(), ReportError> {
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
