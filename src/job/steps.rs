//! Runs the steps of a job in order, and decides what each one and the job come to.

use std::mem;

use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use crate::{
    job::{
        Settings,
        directories::Directories,
        script::{self, End, Script},
        state::{Prepared, State},
    },
    process::Process,
    report::{Outcome, Reporter},
    workflow::{Env, Job, Step},
};

/// How long a step has that runs after its job was cancelled or ran out of time.
const CLEANUP: Duration = Duration::from_secs(5 * 60);

/// The job whose steps are running.
struct Run<'a> {
    directories: &'a Directories,
    report_interval: Duration,
    deadline: Instant,
    /// What steps leave running lives until the job ends.
    processes: Vec<Process>,
}

pub(super) async fn run(
    settings: &Settings,
    job: &Job,
    directories: &Directories,
    state: &mut State,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let timeout = job
        .timeout
        .unwrap_or(settings.timeout)
        .min(settings.timeout);
    let mut run = Run {
        directories,
        report_interval: settings.report_interval,
        deadline: Instant::now() + timeout,
        processes: Vec::new(),
    };
    reporter.plan(job.steps.len());

    let mut outcome = Outcome::Success;
    for (index, step) in job.steps.iter().enumerate() {
        // `None` is a step whose condition is false.
        let Some(prepared) = state.prepare(step, outcome).transpose() else {
            reporter.skip_step(index, outcome);
            state.remember(step, Outcome::Skipped, Outcome::Skipped, &Env::new());
            continue;
        };

        reporter.start_step(index);
        let (step_outcome, outputs) = match prepared {
            Ok(prepared) => {
                // After a cancellation only what cleans up still runs.
                let cancelled = outcome == Outcome::Cancelled;
                run.step(index, step, prepared, cancelled, state, reporter)
                    .await
            }
            Err(error) => {
                reporter.log(format!("Cannot run the step: {error}"));
                (Outcome::Failure, Env::new())
            }
        };
        reporter.end_step(index, step_outcome);

        let conclusion = if step_outcome == Outcome::Failure && step.continue_on_error {
            Outcome::Success
        } else {
            step_outcome
        };
        state.remember(step, step_outcome, conclusion, &outputs);
        // Nothing lets a job continue after its time, or a cancelled one succeed or fail.
        let out_of_time = step_outcome == Outcome::Failure && Instant::now() >= run.deadline;
        if step_outcome == Outcome::Cancelled {
            outcome = Outcome::Cancelled;
        } else if outcome != Outcome::Cancelled && (conclusion == Outcome::Failure || out_of_time) {
            outcome = Outcome::Failure;
        }
    }
    outcome
}

impl Run<'_> {
    /// Runs the script of a step. Returns what it came to and its outputs.
    async fn step(
        &mut self,
        index: usize,
        step: &Step,
        prepared: Prepared,
        cancelled: bool,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        let mut limit = if cancelled || Instant::now() >= self.deadline {
            Instant::now() + CLEANUP
        } else {
            self.deadline
        };
        if let Some(timeout) = step.timeout {
            limit = limit.min(Instant::now() + timeout);
        }

        let started = SystemTime::now();
        let files = self.directories.files(index);
        let mut env = prepared.env;
        let end = match files.create(&mut env).await {
            Ok(()) => {
                let workspace = self.directories.workspace();
                let script = Script {
                    shell: step.shell,
                    file: self.directories.script(index),
                    text: prepared.script,
                    directory: match &prepared.working_directory {
                        Some(directory) => workspace.join(directory),
                        None => workspace,
                    },
                    env,
                    deadline: limit,
                    cancellable: !cancelled,
                    report_interval: self.report_interval,
                };
                script::run(script, &mut self.processes, reporter).await
            }
            Err(error) => Err(error),
        };

        let mut outcome = match end {
            Ok(End::Succeeded) => Outcome::Success,
            Ok(End::Failed) => Outcome::Failure,
            Ok(End::Cancelled) => {
                reporter.log("The job was cancelled.");
                Outcome::Cancelled
            }
            Ok(End::TimedOut) => {
                let after = started.elapsed().unwrap_or_default().as_secs();
                reporter.log(format!("Timed out after {after} seconds."));
                Outcome::Failure
            }
            Err(error) => {
                reporter.log(format!("Cannot run the step: {error}"));
                Outcome::Failure
            }
        };

        let mut outputs = Env::new();
        match files.read().await {
            Ok(mut written) => {
                outputs = mem::take(&mut written.outputs);
                state.apply(written, reporter);
            }
            Err(error) => {
                reporter.log(format!("Cannot read what the step wrote: {error}"));
                if outcome == Outcome::Success {
                    outcome = Outcome::Failure;
                }
            }
        }
        (outcome, outputs)
    }
}
