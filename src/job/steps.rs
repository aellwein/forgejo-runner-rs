//! Runs the steps of a job in order, and decides what each one and the job come to.

use std::mem;

use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use crate::{
    job::{
        Limits, Place,
        actions::Used,
        environment::Control,
        script::{self, End, Script},
        state::{Phase, Prepared, State, Work},
    },
    process::Program,
    report::{Outcome, Reporter},
    workflow::{Env, Job, Step},
};

/// How long a step has that runs after its job was cancelled or ran out of time.
const CLEANUP: Duration = Duration::from_secs(5 * 60);

/// The job whose steps are running.
struct Run<'a> {
    place: &'a Place,
    report_interval: Duration,
    deadline: Instant,
    /// What steps leave running lives until the job ends.
    finished: Vec<Control>,
    /// What the action of each step keeps for its other programs.
    saved: Vec<Env>,
    /// What the job comes to so far.
    outcome: Outcome,
}

/// Runs what comes before the steps, the steps, and what comes after them. `used` holds the
/// action of each step that uses one.
pub(super) async fn run(
    limits: Limits,
    job: &Job,
    used: &[Option<Used>],
    place: &Place,
    state: &mut State,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let mut run = Run {
        place,
        report_interval: limits.report_interval,
        deadline: limits.deadline,
        finished: Vec::new(),
        saved: vec![Env::new(); job.steps.len()],
        outcome: Outcome::Success,
    };
    let steps = || job.steps.iter().zip(used).enumerate();

    for (index, (step, used)) in steps() {
        run.around(index, step, used.as_ref(), Phase::Pre, state, reporter)
            .await;
    }

    // Whether the main program of a step ran, so that there is something to clean up.
    let mut ran = vec![false; job.steps.len()];
    for (index, (step, used)) in steps() {
        let outcome = run.outcome;
        let prepared = state.prepare(step, used.as_ref(), Phase::Main, &run.saved[index], outcome);
        // `None` is a step whose condition is false.
        let Some(prepared) = prepared.transpose() else {
            reporter.skip_step(index, outcome);
            state.remember(step, Outcome::Skipped, Outcome::Skipped, &Env::new());
            continue;
        };

        reporter.start_step(index);
        let (step_outcome, outputs) = match prepared {
            Ok(prepared) => {
                ran[index] = true;
                run.program(index, step, prepared, state, reporter).await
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
        run.count(step_outcome, conclusion);
    }

    // The last to set up is the first to clean up.
    for (index, (step, used)) in steps().rev() {
        if ran[index] {
            run.around(index, step, used.as_ref(), Phase::Post, state, reporter)
                .await;
        }
    }
    run.outcome
}

impl Run<'_> {
    /// Takes into account what a step or one of its programs came to.
    fn count(&mut self, outcome: Outcome, conclusion: Outcome) {
        // Nothing lets a job continue after its time, or a cancelled one succeed or fail.
        let out_of_time = outcome == Outcome::Failure && Instant::now() >= self.deadline;
        if outcome == Outcome::Cancelled {
            self.outcome = Outcome::Cancelled;
        } else if self.outcome != Outcome::Cancelled
            && (conclusion == Outcome::Failure || out_of_time)
        {
            self.outcome = Outcome::Failure;
        }
    }

    /// Runs what an action has to run before or after the steps, if anything.
    async fn around(
        &mut self,
        index: usize,
        step: &Step,
        used: Option<&Used>,
        phase: Phase,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        let Some(action) = used else { return };
        let prepared = state.prepare(step, used, phase, &self.saved[index], self.outcome);
        let Some(prepared) = prepared.transpose() else {
            return;
        };
        let name = if phase == Phase::Pre { "Pre" } else { "Post" };
        reporter.log(format!("{name} {}", action.reference));
        let outcome = match prepared {
            Ok(prepared) => self.program(index, step, prepared, state, reporter).await.0,
            Err(error) => {
                reporter.log(format!("Cannot run it: {error}"));
                Outcome::Failure
            }
        };
        let conclusion = if outcome == Outcome::Failure && step.continue_on_error {
            Outcome::Success
        } else {
            outcome
        };
        self.count(outcome, conclusion);
    }

    /// Runs one program of a step. Returns what it came to and its outputs.
    async fn program(
        &mut self,
        index: usize,
        step: &Step,
        prepared: Prepared,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        // After a cancellation only what cleans up still runs.
        let cancelled = self.outcome == Outcome::Cancelled;
        let mut limit = if cancelled || Instant::now() >= self.deadline {
            Instant::now() + CLEANUP
        } else {
            self.deadline
        };
        if let Some(timeout) = step.timeout {
            limit = limit.min(Instant::now() + timeout);
        }

        let started = SystemTime::now();
        let files = self.place.directories.files(index);
        let mut env = prepared.env;
        let workspace = self.place.directories.workspace();
        let script_file = self.place.directories.script(index);
        let end = async {
            files.create(&mut env, &self.place.environment).await?;
            let (program, directory) = match &prepared.work {
                Work::Script {
                    text,
                    shell,
                    working_directory,
                } => {
                    self.place.environment.write(&script_file, text).await?;
                    let program = Program::Script {
                        shell: *shell,
                        file: &script_file,
                    };
                    let directory = match working_directory {
                        Some(directory) => workspace.join(directory),
                        None => workspace.clone(),
                    };
                    (program, directory)
                }
                Work::Node { file } => (Program::Node { file }, workspace.clone()),
            };
            let script = Script {
                program,
                directory,
                env,
                deadline: limit,
                cancellable: !cancelled,
                report_interval: self.report_interval,
            };
            script::run(
                script,
                &self.place.environment,
                &mut self.finished,
                &mut self.saved[index],
                reporter,
            )
            .await
        }
        .await;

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
        match files.read(&self.place.environment).await {
            Ok(mut written) => {
                outputs = mem::take(&mut written.outputs);
                self.saved[index].append(&mut written.state);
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
