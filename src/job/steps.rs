// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the steps of a job in order, with what their actions run before and after them, and
//! decides what each one and the job come to. The steps of composite actions are run here too,
//! one level at a time: see [`composite`](super::composite).

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use serde_json::{Map, Value};
use tokio::time::{self, Instant};

use crate::{
    action::Runs,
    expression::ExpressionError,
    job::{
        Limits, Place,
        actions::{Bring, Used},
        environment::Control,
        hashing::hash_files,
        meanwhile,
        program::{self, Call, Code},
        state::{Phase, Prepared, State, Work},
    },
    report::{Outcome, Reporter},
    workflow::{Env, Job, Step},
};

/// How long a step has that runs after its job was cancelled or ran out of time.
const CLEANUP: Duration = Duration::from_secs(5 * 60);

/// A step and the action that it uses.
#[derive(Clone)]
pub(super) struct Node<'a> {
    /// Its place among all steps, such as `2`, or `2-0` for a step of a composite action.
    pub(super) id: String,
    pub(super) step: &'a Step,
    pub(super) used: Option<Arc<Used>>,
}

/// The steps of a job or composite action, whose places start with `prefix`.
pub(super) fn nodes<'a>(
    prefix: &str,
    steps: &'a [Step],
    used: &[Option<Arc<Used>>],
) -> Vec<Node<'a>> {
    steps
        .iter()
        .zip(used)
        .enumerate()
        .map(|(index, (step, used))| Node {
            id: format!("{prefix}{index}"),
            step,
            used: used.clone(),
        })
        .collect()
}

/// What a composite action keeps between its phases.
#[derive(Default)]
pub(super) struct Level {
    pub(super) inputs: Env,
    /// Its `steps` context.
    pub(super) steps: Map<String, Value>,
}

/// The job whose steps are running.
pub(super) struct Run<'a> {
    place: &'a Place,
    bring: Bring<'a>,
    /// The actions that were read from the workspace, by the step that uses them.
    found: HashMap<String, Arc<Used>>,
    report_interval: Duration,
    deadline: Instant,
    /// When the composite action that is running must be done, if it has a time of its own.
    pub(super) limit: Option<Instant>,
    /// What steps leave running lives until the job ends.
    finished: Vec<Control>,
    /// What each action keeps for its other programs.
    saved: HashMap<String, Env>,
    /// The steps whose main program ran, so that there is something to clean up.
    ran: HashSet<String>,
    pub(super) levels: HashMap<String, Level>,
    /// What the job, or the composite action that is running, comes to so far.
    pub(super) outcome: Outcome,
    /// Whether the job was cancelled. Only what cleans up runs then.
    cancelled: bool,
}

/// Runs what comes before the steps, the steps, and what comes after them. `used` holds the
/// action of each step that uses one, and `bring` reads those that are only found on the way.
pub(super) async fn run(
    limits: Limits,
    job: &Job,
    used: &[Option<Arc<Used>>],
    bring: Bring<'_>,
    place: &Place,
    state: &mut State,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let mut run = Run {
        place,
        bring,
        found: HashMap::new(),
        report_interval: limits.report_interval,
        deadline: limits.deadline,
        limit: None,
        finished: Vec::new(),
        saved: HashMap::new(),
        ran: HashSet::new(),
        levels: HashMap::new(),
        outcome: Outcome::Success,
        cancelled: false,
    };
    let nodes = nodes("", &job.steps, used);

    for node in &nodes {
        run.pre(node, state, reporter).await;
    }
    for (index, node) in nodes.iter().enumerate() {
        let outcome = run.outcome;
        // `None` is a step whose condition is false.
        let Some(prepared) = run.prepare(node, Phase::Main, state).await.transpose() else {
            reporter.skip_step(index, outcome);
            run.skip(node, state);
            continue;
        };
        reporter.start_step(index);
        let (step_outcome, outputs) = run.main(node, prepared, state, reporter).await;
        reporter.end_step(index, step_outcome);
        run.finish(node, step_outcome, &outputs, state, reporter);
    }
    // The last to set up is the first to clean up.
    for node in nodes.iter().rev() {
        run.post(node, state, reporter).await;
    }
    run.outcome
}

impl Run<'_> {
    pub(super) async fn prepare<'a>(
        &self,
        node: &'a Node<'_>,
        phase: Phase,
        state: &mut State,
    ) -> Result<Option<Prepared<'a>>, ExpressionError> {
        let nothing = Env::new();
        let saved = self.saved.get(&node.id).unwrap_or(&nothing);
        let used = node.used.as_deref();
        state.forget_hashes();
        loop {
            match state.prepare(node.step, used, phase, saved, self.outcome) {
                // Each round knows one more, until there is nothing left to ask for.
                Err(ExpressionError::Unhashed(patterns)) => {
                    let workspace = self.place.directories.workspace();
                    let hash = hash_files(&self.place.environment, &workspace, &patterns);
                    let hash = Box::pin(hash).await;
                    let hash = hash.map_err(|error| ExpressionError::Hashing(error.to_string()))?;
                    state.hashed(patterns, hash);
                }
                prepared => return prepared,
            }
        }
    }

    /// Takes note of a step whose condition is false.
    pub(super) fn skip(&self, node: &Node<'_>, state: &mut State) {
        state.remember(node.step, Outcome::Skipped, Outcome::Skipped, &Env::new());
    }

    /// Takes note of what a step came to.
    pub(super) fn finish(
        &mut self,
        node: &Node<'_>,
        outcome: Outcome,
        outputs: &Env,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        let conclusion = state.conclusion(node.step, outcome, reporter);
        state.remember(node.step, outcome, conclusion, outputs);
        self.count(outcome, conclusion);
    }

    /// Takes into account what a step or one of its programs came to.
    fn count(&mut self, outcome: Outcome, conclusion: Outcome) {
        // Nothing lets a job continue after its time, or a cancelled one succeed or fail.
        let out_of_time = outcome == Outcome::Failure && Instant::now() >= self.deadline;
        if outcome == Outcome::Cancelled {
            self.cancelled = true;
            self.outcome = Outcome::Cancelled;
        } else if self.outcome != Outcome::Cancelled
            && (conclusion == Outcome::Failure || out_of_time)
        {
            self.outcome = Outcome::Failure;
        }
    }

    /// Runs the step itself. Returns what it came to and its outputs.
    pub(super) async fn main(
        &mut self,
        node: &Node<'_>,
        prepared: Result<Prepared<'_>, ExpressionError>,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        let Prepared { env, work, timeout } = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                reporter.log(format!("Cannot run the step: {error}"));
                return (Outcome::Failure, Env::new());
            }
        };
        self.ran.insert(node.id.clone());
        match work {
            Work::Program(code) => {
                self.program(node, code, (env, timeout), state, reporter)
                    .await
            }
            Work::Composite(action) => {
                self.composite(node, action, (env, timeout), state, reporter)
                    .await
            }
            Work::Local(path) => self.local(node, &path, state, reporter).await,
        }
    }

    /// Reads the action of a step from the workspace and then runs the step.
    async fn local(
        &mut self,
        node: &Node<'_>,
        path: &str,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        let used = match self.read(node, path, reporter).await {
            Ok(used) => Arc::new(used),
            Err(outcome) => return (outcome, Env::new()),
        };
        self.found.insert(node.id.clone(), Arc::clone(&used));
        let composite = matches!(used.manifest.runs, Runs::Composite(_));
        let node = Node {
            used: Some(used),
            ..node.clone()
        };
        // What the actions within run before their steps has not run yet. An action in the
        // workspace itself has no such part.
        if composite {
            Box::pin(self.pre(&node, state, reporter)).await;
        }
        match self.prepare(&node, Phase::Main, state).await.transpose() {
            Some(prepared) => Box::pin(self.main(&node, prepared, state, reporter)).await,
            None => (Outcome::Skipped, Env::new()),
        }
    }

    /// Reads an action from the workspace, while the task goes on to be reported.
    async fn read(
        &mut self,
        node: &Node<'_>,
        path: &str,
        reporter: &mut Reporter<'_>,
    ) -> Result<Used, Outcome> {
        let limits = Limits {
            deadline: self.deadline,
            report_interval: self.report_interval,
        };
        let action = self.bring.local(path, &node.id);
        // A step that cleans up must not be stopped by what the job is cleaning up after.
        let action = if self.cancelled || Instant::now() >= self.deadline {
            let bounded = time::timeout(CLEANUP, action).await;
            bounded.map_err(|_| Outcome::Failure)?
        } else {
            meanwhile(action, limits, "reading an action", reporter).await?
        };
        action.map_err(|problem| {
            reporter.log(problem);
            Outcome::Failure
        })
    }

    /// Runs what the action of a step has to run before the steps, if anything.
    pub(super) async fn pre(
        &mut self,
        node: &Node<'_>,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        self.around(node, Phase::Pre, state, reporter).await;
    }

    /// Runs what the action of a step that ran has to run after the steps, if anything.
    pub(super) async fn post(
        &mut self,
        node: &Node<'_>,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        if self.ran.contains(&node.id) {
            self.around(node, Phase::Post, state, reporter).await;
        }
    }

    async fn around(
        &mut self,
        node: &Node<'_>,
        phase: Phase,
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) {
        let mut node = node.clone();
        node.used = node.used.or_else(|| self.found.get(&node.id).cloned());
        let node = &node;
        let Some(used) = &node.used else { return };
        let Some(prepared) = self.prepare(node, phase, state).await.transpose() else {
            return;
        };
        let name = if phase == Phase::Pre { "Pre" } else { "Post" };
        let outcome = match prepared {
            Ok(Prepared { env, work, timeout }) => {
                // Its steps count for themselves.
                if let Work::Composite(action) = work {
                    self.composite_around(node, phase, action, env, state, reporter)
                        .await;
                    return;
                }
                // Else it is a program: an action that was not read has no `used` to get here.
                let Work::Program(code) = work else { return };
                reporter.log(format!("{name} {}", used.uses));
                let settings = (env, timeout);
                self.program(node, code, settings, state, reporter).await.0
            }
            Err(error) => {
                reporter.log(format!("{name} {}", used.uses));
                reporter.log(format!("Cannot run it: {error}"));
                Outcome::Failure
            }
        };
        let conclusion = state.conclusion(node.step, outcome, reporter);
        self.count(outcome, conclusion);
    }

    async fn program(
        &mut self,
        node: &Node<'_>,
        code: Code,
        (env, timeout): (Env, Option<Duration>),
        state: &mut State,
        reporter: &mut Reporter<'_>,
    ) -> (Outcome, Env) {
        let limit = if self.cancelled || Instant::now() >= self.deadline {
            Instant::now() + CLEANUP
        } else {
            self.deadline
        };
        let timeout = timeout.map(|timeout| Instant::now() + timeout);
        let limit = [self.limit, timeout]
            .into_iter()
            .flatten()
            .fold(limit, Ord::min);
        let call = Call {
            id: node.id.clone(),
            code,
            env,
            limit,
            cancellable: !self.cancelled,
        };
        program::run(
            call,
            self.place,
            self.report_interval,
            &mut self.finished,
            self.saved.entry(node.id.clone()).or_default(),
            state,
            reporter,
        )
        .await
    }
}
