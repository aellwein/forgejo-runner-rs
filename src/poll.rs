// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Asks the server for tasks and runs them, as many at once as the runner has slots.

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroUsize,
    sync::Arc,
    time::Duration,
};

use tokio::{
    sync::watch,
    task::{self, JoinError, JoinSet},
    time,
};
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
    settings: Arc<Settings>,
    /// The version of the task queue that the server told last, or 0 to make it look again.
    tasks_version: i64,
    /// Kept until a fetch succeeds, so that the server can hand out the same task again if its
    /// answer got lost.
    request_key: Uuid,
    /// How many tasks to run at once.
    capacity: usize,
    running: JoinSet<()>,
    /// The slot of each running task.
    slots: HashMap<task::Id, usize>,
}

impl Poller {
    #[must_use]
    pub fn new(client: Client, interval: Duration, settings: Settings) -> Self {
        Self {
            client,
            interval,
            settings: Arc::new(settings),
            tasks_version: 0,
            request_key: Uuid::new_v4(),
            capacity: 1,
            running: JoinSet::new(),
            slots: HashMap::new(),
        }
    }

    /// Runs up to `capacity` tasks at once, instead of one.
    #[must_use]
    pub fn with_capacity(mut self, capacity: NonZeroUsize) -> Self {
        self.capacity = capacity.get();
        self
    }

    /// Fetches and runs tasks until `shutdown` turns true. The tasks that are running then are
    /// finished first.
    pub async fn run(mut self, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() {
            let full = self.slots.len() >= self.capacity;
            if !full {
                match self.fetch().await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => warn!(error = %error, "cannot fetch a task"),
                }
            }
            // Only the pause is interrupted: a fetch that is dropped halfway can lose a task.
            tokio::select! {
                () = time::sleep(self.interval), if !full => {}
                Some(ended) = self.running.join_next_with_id() => self.release(ended),
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
        self.finish_running().await;
    }

    /// Fetches once and runs what came back to its end. Tells whether there was a task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be asked for a task.
    pub async fn poll_once(&mut self) -> Result<bool, ClientError> {
        let fetched = self.fetch().await?;
        self.finish_running().await;
        Ok(fetched)
    }

    /// Asks for as many tasks as there are free slots, and starts them.
    async fn fetch(&mut self) -> Result<bool, ClientError> {
        let free = self.capacity.saturating_sub(self.slots.len());
        let request = FetchTaskRequest {
            tasks_version: self.tasks_version,
            task_capacity: i64::try_from(free).ok(),
        };
        let response = self.client.fetch_task(&request, self.request_key).await?;
        self.request_key = Uuid::new_v4();

        let tasks: Vec<Task> = response
            .task
            .into_iter()
            .chain(response.additional_tasks)
            .collect();
        let fetched = !tasks.is_empty();
        self.tasks_version = if fetched {
            0
        } else {
            self.tasks_version.max(response.tasks_version)
        };
        for task in tasks {
            self.start(task);
        }
        Ok(fetched)
    }

    /// Runs `task` in the lowest free slot.
    fn start(&mut self, task: Task) {
        let taken: BTreeSet<usize> = self.slots.values().copied().collect();
        let slot = (0..).find(|slot| !taken.contains(slot)).unwrap_or_default();
        let (client, settings) = (self.client.clone(), Arc::clone(&self.settings));
        let interval = self.interval;
        let handle = self.running.spawn(async move {
            handle(&client, &settings, slot, interval, &task).await;
        });
        self.slots.insert(handle.id(), slot);
    }

    /// Frees the slot of a task that has ended.
    fn release(&mut self, ended: Result<(task::Id, ()), JoinError>) {
        self.slots.remove(&ended_task(ended));
    }

    async fn finish_running(&mut self) {
        while let Some(ended) = self.running.join_next_with_id().await {
            self.release(ended);
        }
    }
}

async fn handle(
    client: &Client,
    settings: &Settings,
    slot: usize,
    interval: Duration,
    task: &Task,
) {
    info!(task = task.id, "task received");
    let mut reporter = Reporter::new(client, task.id, interval);
    let outcome = job::run(task, settings, slot, &mut reporter).await;
    match reporter.finish(outcome).await {
        Ok(()) => info!(task = task.id, ?outcome, "task reported"),
        Err(error) => error!(task = task.id, %error, "cannot report the task"),
    }
}

/// Which task has ended.
fn ended_task(ended: Result<(task::Id, ()), JoinError>) -> task::Id {
    match ended {
        Ok((id, ())) => id,
        Err(error) => {
            error!(%error, "a task broke off");
            error.id()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tells_which_task_ended_also_if_it_panicked() {
        let mut running = JoinSet::new();
        let id = running.spawn(async { panic!("on purpose") }).id();

        let ended = running.join_next_with_id().await.unwrap();

        assert_eq!(ended_task(ended), id);
    }
}
