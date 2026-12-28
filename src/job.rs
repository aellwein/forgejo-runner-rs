//! Runs one task.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use prost_types::value::Kind;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::warn;

use crate::{
    label::{Backend, Label},
    process::Process,
    proto::runner::Task,
    report::{Outcome, Reporter},
    workflow::{Env, Job, Step},
};

/// Something left running can keep the output of an ended script open. It is read until it has
/// been quiet for `QUIET`, but no longer than `DRAIN`.
const QUIET: Duration = Duration::from_millis(500);
const DRAIN: Duration = Duration::from_secs(5);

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

/// Why the steps of a job stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Cancelled,
    TimedOut,
}

/// What the steps of a job share.
struct Shared {
    env: Env,
    workspace: PathBuf,
    report_interval: Duration,
    /// What steps leave running lives until the job ends.
    processes: Vec<Process>,
}

/// The value of `name` in the context of the task.
fn context<'a>(task: &'a Task, name: &str) -> Option<&'a str> {
    match task.context.as_ref()?.fields.get(name)?.kind.as_ref()? {
        Kind::StringValue(value) => Some(value),
        _ => None,
    }
}

/// Runs `task` and writes its log and the state of its steps to `reporter`.
///
/// The task holds secrets, so it must not be logged as a whole.
pub async fn run(task: &Task, settings: &Settings, reporter: &mut Reporter<'_>) -> Outcome {
    reporter.log(format!(
        "forgejo-runner-rs {} received job {:?} of {}",
        env!("CARGO_PKG_VERSION"),
        context(task, "job").unwrap_or("unknown"),
        context(task, "repository").unwrap_or("an unknown repository"),
    ));
    let job = match prepare(task, settings) {
        Ok(job) => job,
        Err(problem) => {
            reporter.log(problem);
            return Outcome::Failure;
        }
    };

    let directory = settings.work_dir.join(task.id.to_string());
    let outcome = match create_workspace(&directory).await {
        Ok(workspace) => run_steps(task, settings, &job, &directory, &workspace, reporter).await,
        Err(error) => {
            reporter.log(format!("Cannot create the workspace: {error}"));
            Outcome::Failure
        }
    };
    if let Err(error) = tokio::fs::remove_dir_all(&directory).await {
        warn!(task = task.id, %error, "cannot remove the workspace");
    }
    outcome
}

fn prepare(task: &Task, settings: &Settings) -> Result<Job, String> {
    let payload = task.workflow_payload.as_deref().unwrap_or_default();
    let payload = std::str::from_utf8(payload).map_err(|_| "The workflow is not UTF-8.")?;
    let job = Job::parse(payload).map_err(|error| format!("Cannot run this job: {error}."))?;
    let label = job
        .runs_on
        .iter()
        .find_map(|name| settings.labels.iter().find(|label| label.name == *name))
        .ok_or_else(|| format!("No label of this runner matches {:?}.", job.runs_on))?;
    match label.backend {
        Backend::Host => Ok(job),
        Backend::Container { .. } => Err(format!(
            "Cannot run this job: the label {:?} asks for a container, which is not supported yet.",
            label.name
        )),
    }
}

/// An empty directory that only the runner can open.
async fn create_workspace(directory: &Path) -> io::Result<PathBuf> {
    match tokio::fs::remove_dir_all(directory).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let workspace = directory.join("workspace");
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&workspace)
        .await?;
    Ok(workspace)
}

fn job_env(task: &Task, workspace: &Path) -> Env {
    let mut env = Env::new();
    let workspace = workspace.display().to_string();
    for (name, value) in [
        ("CI", Some("true")),
        ("FORGEJO_ACTIONS", Some("true")),
        ("GITHUB_ACTIONS", Some("true")),
        ("GITHUB_WORKSPACE", Some(workspace.as_str())),
        ("GITHUB_JOB", context(task, "job")),
        ("GITHUB_REPOSITORY", context(task, "repository")),
        ("GITHUB_SHA", context(task, "sha")),
        ("GITHUB_REF", context(task, "ref")),
    ] {
        if let Some(value) = value {
            env.insert(name.to_owned(), value.to_owned());
        }
    }
    env
}

async fn run_steps(
    task: &Task,
    settings: &Settings,
    job: &Job,
    directory: &Path,
    workspace: &Path,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let timeout = job
        .timeout
        .unwrap_or(settings.timeout)
        .min(settings.timeout);
    let deadline = Instant::now() + timeout;
    let mut shared = Shared {
        env: job_env(task, workspace),
        workspace: workspace.to_owned(),
        report_interval: settings.report_interval,
        processes: Vec::new(),
    };
    reporter.plan(job.steps.len());

    let mut outcome = Outcome::Success;
    for (index, step) in job.steps.iter().enumerate() {
        // After a failure the remaining steps are skipped, as their default condition says.
        if outcome != Outcome::Success {
            reporter.skip_step(index, outcome);
            continue;
        }
        reporter.start_step(index);
        let started = SystemTime::now();
        let file = directory.join(format!("step-{index}"));
        let step_deadline = step
            .timeout
            .map_or(deadline, |timeout| deadline.min(Instant::now() + timeout));
        let result = run_step(step, &file, step_deadline, &mut shared, reporter).await;
        let step_outcome = match result {
            Ok(Ok(true)) => Outcome::Success,
            Ok(Ok(false)) => Outcome::Failure,
            Ok(Err(Stop::Cancelled)) => {
                reporter.log("The job was cancelled.");
                outcome = Outcome::Cancelled;
                Outcome::Cancelled
            }
            Ok(Err(Stop::TimedOut)) => {
                let after = started.elapsed().unwrap_or_default().as_secs();
                reporter.log(format!("Timed out after {after} seconds."));
                Outcome::Failure
            }
            Err(error) => {
                reporter.log(format!("Cannot run the step: {error}"));
                Outcome::Failure
            }
        };
        reporter.end_step(index, step_outcome);
        if step_outcome == Outcome::Failure && !step.continue_on_error {
            outcome = Outcome::Failure;
        }
    }
    outcome
}

/// Runs one step. Tells whether its script succeeded, or why it was stopped.
async fn run_step(
    step: &Step,
    file: &Path,
    deadline: Instant,
    shared: &mut Shared,
    reporter: &mut Reporter<'_>,
) -> io::Result<Result<bool, Stop>> {
    tokio::fs::write(file, &step.script).await?;
    let directory = match &step.working_directory {
        Some(directory) => shared.workspace.join(directory),
        None => shared.workspace.clone(),
    };
    let mut env = shared.env.clone();
    env.extend(step.env.clone());
    let (mut process, mut output) = Process::start(step.shell, file, &directory, &env)?;

    let mut ticks = tokio::time::interval(shared.report_interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut status = None;
    let mut reading = true;
    let mut drain_end = deadline;
    // The deadline of the step while it runs, then the end of reading its output.
    let wake = tokio::time::sleep_until(deadline);
    tokio::pin!(wake);
    let stop = loop {
        if status.is_some() && !reading {
            break None;
        }
        tokio::select! {
            line = output.recv(), if reading => match line {
                Some(line) => {
                    reporter.log(line);
                    if status.is_some() {
                        wake.as_mut().reset(drain_end.min(Instant::now() + QUIET));
                    }
                }
                None => reading = false,
            },
            ended = process.wait(), if status.is_none() => {
                status = Some(ended?);
                drain_end = Instant::now() + DRAIN;
                wake.as_mut().reset(Instant::now() + QUIET);
            }
            () = &mut wake => break status.is_none().then_some(Stop::TimedOut),
            _ = ticks.tick() => match reporter.sync().await {
                Ok(false) => {}
                Ok(true) => break Some(Stop::Cancelled),
                // The lines stay with the reporter, which tries again.
                Err(error) => warn!(%error, "cannot report the running task"),
            },
        }
    };
    if let Some(stop) = stop {
        process.stop().await;
        // What the script wrote while it was stopping may still be on its way.
        let rest = async {
            while let Ok(Some(line)) = tokio::time::timeout(QUIET, output.recv()).await {
                reporter.log(line);
            }
        };
        // Nothing is lost that matters if something keeps writing for longer.
        let _ = tokio::time::timeout(DRAIN, rest).await;
        return Ok(Err(stop));
    }
    shared.processes.push(process);
    Ok(Ok(status.is_some_and(|status| status.success())))
}
