//! Reads the job of a task, and decides whether and where it runs.

use std::{fmt::Display, str};

use serde_json::{Map, Value};

use crate::{
    expression::{Scope, Status},
    label::{Backend, Label},
    proto::runner::{Result as TaskResult, Task},
    workflow::Job,
};

fn cannot(error: &dyn Display) -> String {
    format!("Cannot run this job: {error}.")
}

/// What the status functions say before a job runs: they ask about the jobs it needs.
fn status_of_needs(task: &Task) -> Status {
    let needs = |result| task.needs.values().any(|need| need.result() == result);
    if needs(TaskResult::Failure) {
        Status::Failure
    } else if needs(TaskResult::Skipped) || needs(TaskResult::Cancelled) {
        Status::Skipped
    } else {
        Status::Success
    }
}

/// `None` if the condition of the job is false, an error with the reason if it cannot run.
pub(super) fn job(
    task: &Task,
    labels: &[Label],
    contexts: &Map<String, Value>,
) -> Result<Option<Job>, String> {
    let payload = task.workflow_payload.as_deref().unwrap_or_default();
    let payload = str::from_utf8(payload).map_err(|_| "The workflow is not UTF-8.")?;
    let job = Job::parse(payload).map_err(|error| cannot(&error))?;

    let scope = Scope {
        contexts,
        status: status_of_needs(task),
    };
    let runs = scope.condition(job.condition.as_deref());
    if !runs.map_err(|error| cannot(&error))? {
        return Ok(None);
    }

    let runs_on = job
        .runs_on
        .iter()
        .map(|name| scope.interpolate(name))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| cannot(&error))?;
    let label = runs_on
        .iter()
        .find_map(|name| labels.iter().find(|label| label.name == *name))
        .ok_or_else(|| format!("No label of this runner matches {runs_on:?}."))?;
    match label.backend {
        Backend::Host => Ok(Some(job)),
        Backend::Container { .. } => Err(format!(
            "Cannot run this job: the label {:?} asks for a container, which is not supported yet.",
            label.name
        )),
    }
}
