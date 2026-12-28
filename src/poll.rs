// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Asks the server for tasks and runs them, one at a time.

use std::time::Duration;

use tokio::{sync::watch, time};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    client::{Client, ClientError},
    job::{self, Settings},
    proto::runner::{FetchTaskRequest, Task},
    report::Reporter,
};

#[derive(Debug)]
pub struct Poller {
    client: Client,
    interval: Duration,
    settings: Settings,
    /// The version of the task queue that the server told last, or 0 to make it look again.
    tasks_version: i64,
    /// Kept until a fetch succeeds, so that the server can hand out the same task again if its
    /// answer got lost.
    request_key: Uuid,
}

impl Poller {
    #[must_use]
    pub fn new(client: Client, interval: Duration, settings: Settings) -> Self {
        Self {
            client,
            interval,
            settings,
            tasks_version: 0,
            request_key: Uuid::new_v4(),
        }
    }

    /// Fetches and runs tasks until `shutdown` turns true. A task that is running then is
    /// finished first.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() {
            match self.poll_once().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => warn!(error = %error, "cannot fetch a task"),
            }
            // Only the pause is interrupted: a fetch that is dropped halfway can lose a task.
            tokio::select! {
                () = time::sleep(self.interval) => {}
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
    }

    /// Fetches once and runs what came back. Tells whether there was a task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be asked for a task.
    pub async fn poll_once(&mut self) -> Result<bool, ClientError> {
        let request = FetchTaskRequest {
            tasks_version: self.tasks_version,
            task_capacity: Some(1),
        };
        let response = self.client.fetch_task(&request, self.request_key).await?;
        self.request_key = Uuid::new_v4();

        let tasks: Vec<Task> = response
            .task
            .into_iter()
            .chain(response.additional_tasks)
            .collect();
        self.tasks_version = if tasks.is_empty() {
            self.tasks_version.max(response.tasks_version)
        } else {
            0
        };
        for task in &tasks {
            self.handle(task).await;
        }
        Ok(!tasks.is_empty())
    }

    async fn handle(&self, task: &Task) {
        info!(task = task.id, "task received");
        let mut reporter = Reporter::new(&self.client, task.id, self.interval);
        let outcome = job::run(task, &self.settings, &mut reporter).await;
        match reporter.finish(outcome).await {
            Ok(()) => info!(task = task.id, ?outcome, "task reported"),
            Err(error) => error!(task = task.id, %error, "cannot report the task"),
        }
    }
}
