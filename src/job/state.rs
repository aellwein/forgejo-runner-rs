//! What the steps of a job share and pass on to each other: the contexts and the environment.

use serde_json::{Map, Value, json};

use crate::{
    expression::{ExpressionError, Scope, Status},
    job::files::Written,
    report::{Outcome, Reporter},
    workflow::{Env, Job, Step},
};

pub(super) struct State {
    /// Holds secrets, so it must not be logged.
    contexts: Map<String, Value>,
    env: Env,
    /// The `PATH` of a step that sets none.
    path: Option<String>,
    /// Directories that steps added to `PATH`, the latest first.
    paths: Vec<String>,
    /// The `steps` context.
    steps: Map<String, Value>,
}

/// A step with its expressions evaluated.
pub(super) struct Prepared {
    pub(super) script: String,
    pub(super) env: Env,
    pub(super) working_directory: Option<String>,
}

fn result_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Success => "success",
        Outcome::Failure => "failure",
        Outcome::Cancelled => "cancelled",
        Outcome::Skipped => "skipped",
    }
}

/// What the status functions say in a job that stands at `outcome`.
fn status_of(outcome: Outcome) -> Status {
    match outcome {
        Outcome::Success | Outcome::Skipped => Status::Success,
        Outcome::Failure => Status::Failure,
        Outcome::Cancelled => Status::Cancelled,
    }
}

/// Replaces the expressions in the values of `env`.
fn interpolate_env(env: &Env, scope: &Scope<'_>) -> Result<Env, ExpressionError> {
    env.iter()
        .map(|(name, value)| Ok((name.clone(), scope.interpolate(value)?)))
        .collect()
}

impl State {
    /// Starts with `env`, to which the environment of the workflow and then of the job are
    /// added, each seeing the one before.
    pub(super) fn new(
        contexts: Map<String, Value>,
        env: Env,
        path: Option<String>,
        job: &Job,
    ) -> Result<Self, ExpressionError> {
        let mut state = Self {
            contexts,
            env,
            path,
            paths: Vec::new(),
            steps: Map::new(),
        };
        for level in [&job.workflow_env, &job.env] {
            let mut env = state.env.clone();
            state.show_env(&env);
            env.extend(interpolate_env(level, &state.scope(Status::Success))?);
            state.env = env;
        }
        Ok(state)
    }

    fn scope(&self, status: Status) -> Scope<'_> {
        Scope {
            contexts: &self.contexts,
            status,
        }
    }

    /// Makes `env` the `env` context.
    fn show_env(&mut self, env: &Env) {
        self.contexts.insert("env".to_owned(), json!(env));
    }

    /// Evaluates a step of a job that stands at `outcome`. `None` if its condition is false.
    pub(super) fn prepare(
        &mut self,
        step: &Step,
        outcome: Outcome,
    ) -> Result<Option<Prepared>, ExpressionError> {
        let status = status_of(outcome);
        self.contexts
            .insert("steps".to_owned(), self.steps.clone().into());
        self.contexts
            .insert("job".to_owned(), json!({ "status": result_name(outcome) }));
        // The condition sees the environment of the step.
        let mut env = self.env.clone();
        self.show_env(&env);
        env.extend(interpolate_env(&step.env, &self.scope(status))?);
        self.show_env(&env);
        let scope = self.scope(status);
        if !scope.condition(step.condition.as_deref())? {
            return Ok(None);
        }
        let script = scope.interpolate(&step.script)?;
        let working_directory = step
            .working_directory
            .as_deref()
            .map(|directory| scope.interpolate(directory))
            .transpose()?;
        if !self.paths.is_empty() {
            let path = env
                .get("PATH")
                .cloned()
                .or_else(|| self.path.clone())
                .unwrap_or_default();
            let path = format!("{}:{path}", self.paths.join(":"));
            env.insert("PATH".to_owned(), path);
        }
        Ok(Some(Prepared {
            script,
            env,
            working_directory,
        }))
    }

    /// Takes over the environment and the paths that a step wrote.
    pub(super) fn apply(&mut self, written: Written, reporter: &mut Reporter<'_>) {
        for path in written.paths {
            self.paths.insert(0, path);
        }
        for (name, value) in written.env {
            // These describe the job, which a step cannot change.
            if name.starts_with("GITHUB_") || name.starts_with("FORGEJO_") {
                reporter.log(format!(
                    "{name} is set by the runner and cannot be changed."
                ));
            } else {
                self.env.insert(name, value);
            }
        }
    }

    /// Adds a step to the `steps` context, if it has an id.
    pub(super) fn remember(
        &mut self,
        step: &Step,
        outcome: Outcome,
        conclusion: Outcome,
        outputs: &Env,
    ) {
        if let Some(id) = &step.id {
            self.steps.insert(
                id.clone(),
                json!({
                    "outcome": result_name(outcome),
                    "conclusion": result_name(conclusion),
                    "outputs": outputs,
                }),
            );
        }
    }

    /// The scope of the outputs of the job, which sees every step.
    pub(super) fn after_the_steps(&mut self) -> Scope<'_> {
        self.contexts
            .insert("steps".to_owned(), self.steps.clone().into());
        self.scope(Status::Success)
    }
}
