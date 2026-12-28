//! Runs one task: prepares its job and its directory, runs the steps and sets the outputs.

mod directories;
mod files;
mod outputs;
mod prepare;
mod script;
mod state;
mod steps;

use std::{path::PathBuf, time::Duration};

use serde_json::{Map, Value};
use tracing::warn;

use self::{directories::Directories, state::State};
use crate::{
    context,
    label::Label,
    proto::runner::Task,
    report::{Outcome, Reporter},
    workflow::Job,
};

#[derive(Debug, Clone)]
pub struct Settings {
    pub labels: Vec<Label>,
    /// Holds a directory for each running task.
    pub work_dir: PathBuf,
    /// The longest a job may run.
    pub timeout: Duration,
    /// How often the log and the state of a running task are sent.
    pub report_interval: Duration,
}

/// Runs `task` and writes its log and the state of its steps to `reporter`.
///
/// The task holds secrets, so it must not be logged as a whole.
pub async fn run(task: &Task, settings: &Settings, reporter: &mut Reporter<'_>) -> Outcome {
    let github = context::github(task);
    for secret in context::secrets_of(task, &github) {
        reporter.mask(secret);
    }
    let text = |name: &str| github.get(name).and_then(Value::as_str);
    reporter.log(format!(
        "forgejo-runner-rs {} received job {:?} of {}",
        env!("CARGO_PKG_VERSION"),
        text("job").unwrap_or("unknown"),
        text("repository").unwrap_or("an unknown repository"),
    ));

    let contexts = context::of_task(task, &github);
    let job = match prepare::job(task, &settings.labels, &contexts) {
        Ok(Some(job)) => job,
        Ok(None) => {
            reporter.log("The condition of the job is false, so it is skipped.");
            return Outcome::Skipped;
        }
        Err(problem) => {
            reporter.log(problem);
            return Outcome::Failure;
        }
    };

    let root = settings.work_dir.join(task.id.to_string());
    let event = github.get("event").unwrap_or(&Value::Null);
    let directories = match Directories::create(root, event).await {
        Ok(directories) => directories,
        Err(error) => {
            reporter.log(format!("Cannot create the workspace: {error}"));
            return Outcome::Failure;
        }
    };
    let outcome = execute(settings, &job, &directories, contexts, &github, reporter).await;
    if let Err(error) = directories.remove().await {
        warn!(task = task.id, %error, "cannot remove the workspace");
    }
    outcome
}

/// Runs a job that has its directory.
async fn execute(
    settings: &Settings,
    job: &Job,
    directories: &Directories,
    mut contexts: Map<String, Value>,
    github: &Map<String, Value>,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let mut env = context::default_env(github);
    directories.describe(&mut contexts, &mut env);
    let mut state = match State::new(contexts, env, job) {
        Ok(state) => state,
        Err(error) => {
            reporter.log(format!("Cannot set the environment of the job: {error}."));
            return Outcome::Failure;
        }
    };
    let outcome = steps::run(settings, job, directories, &mut state, reporter).await;
    outputs::set(job, &state.after_the_steps(), reporter);
    outcome
}
