//! Reports the state and the log of one task to the server.

use std::time::{Duration, SystemTime};

use thiserror::Error;
use tracing::warn;

use crate::{
    client::{Client, ClientError},
    proto::runner::{LogRow, TaskState, UpdateLogRequest, UpdateTaskRequest},
};

const ATTEMPTS: u32 = 10;
const LONGEST_DELAY: Duration = Duration::from_secs(30);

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
            retry_delay,
        }
    }

    pub fn log(&mut self, line: impl Into<String>) {
        self.pending.push(LogRow {
            time: Some(SystemTime::now().into()),
            content: line.into(),
        });
    }

    /// Sends the rest of the log and then the outcome, retrying while the server is unreachable.
    ///
    /// # Errors
    ///
    /// Fails if the server refuses the report or stays unreachable.
    pub async fn finish(mut self, outcome: Outcome) -> Result<(), ReportError> {
        let state = TaskState {
            id: self.task_id,
            result: crate::proto::runner::Result::from(outcome).into(),
            started_at: Some(self.started_at.into()),
            stopped_at: Some(SystemTime::now().into()),
            steps: Vec::new(),
        };
        let mut delay = self.retry_delay;
        let mut attempt = 1;
        loop {
            match self.try_finish(&state).await {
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
    async fn try_finish(&mut self, state: &TaskState) -> Result<(), ReportError> {
        // A retry of the result must not send to the log again: the server has closed it.
        while !self.log_closed {
            let sent = self.pending.len();
            self.send_log().await?;
            self.log_closed = self.pending.is_empty();
            if !self.log_closed && self.pending.len() == sent {
                return Err(ReportError::Stalled);
            }
        }
        let request = UpdateTaskRequest {
            state: Some(state.clone()),
            outputs: Default::default(),
        };
        self.client.update_task(&request).await?;
        Ok(())
    }

    async fn send_log(&mut self) -> Result<(), ReportError> {
        let request = UpdateLogRequest {
            task_id: self.task_id,
            index: self.offset,
            rows: self.pending.clone(),
            no_more: true,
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
