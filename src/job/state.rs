//! What the steps of a job share and pass on to each other: the contexts and the environment.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::{
    expression::{ExpressionError, Scope, Status},
    job::{actions::Used, files::Written},
    report::{Outcome, Reporter},
    workflow::{Env, Job, Run, Shell, Step},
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
    pub(super) env: Env,
    pub(super) work: Work,
}

pub(super) enum Work {
    Script {
        text: String,
        shell: Shell,
        working_directory: Option<String>,
    },
    /// The JavaScript file of an action.
    Node { file: PathBuf },
}

/// Which of the programs of a step runs. A script has only the main one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Pre,
    Main,
    Post,
}

/// The variable in which an action finds its input `name`.
fn input_variable(name: &str) -> String {
    let name: String = name
        .to_uppercase()
        .chars()
        .map(|c| match c {
            'A'..='Z' | '0'..='9' | '-' => c,
            _ => '_',
        })
        .collect();
    format!("INPUT_{name}")
}

/// Adds what an action gets: its inputs, what its earlier programs saved, and where it is.
fn show_action(
    env: &mut Env,
    used: &Used,
    with: &Env,
    saved: &Env,
    scope: &Scope<'_>,
) -> Result<(), ExpressionError> {
    let mut inputs = Env::new();
    for (name, value) in with {
        inputs.insert(input_variable(name), scope.interpolate(value)?);
    }
    for (name, input) in &used.manifest.inputs {
        let variable = input_variable(name);
        if let Some(default) = &input.default
            && !inputs.contains_key(&variable)
        {
            inputs.insert(variable, scope.interpolate(default)?);
        }
    }
    env.extend(inputs);
    for (name, value) in saved {
        env.insert(format!("STATE_{name}"), value.clone());
    }
    let reference = &used.reference;
    let repository = format!("{}/{}", reference.owner, reference.repository);
    for (name, value) in [
        ("PATH", used.directory.display().to_string()),
        ("REPOSITORY", repository),
        ("REF", reference.git_ref.clone()),
    ] {
        env.insert(format!("GITHUB_ACTION_{name}"), value);
    }
    Ok(())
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

    /// Evaluates the `phase` of a step of a job that stands at `outcome`. `used` is its action,
    /// if it uses one, and `saved` what that kept. `None` if there is nothing to run, as the
    /// condition is false or the action has no such program.
    pub(super) fn prepare(
        &mut self,
        step: &Step,
        used: Option<&Used>,
        phase: Phase,
        saved: &Env,
        outcome: Outcome,
    ) -> Result<Option<Prepared>, ExpressionError> {
        let node = used.map(|used| &used.manifest.node);
        // What runs before and after the steps does so unless its action says otherwise.
        let (program, condition) = match phase {
            Phase::Main => (node.map(|node| &node.main), step.condition.as_deref()),
            Phase::Pre => (
                node.and_then(|node| node.pre.as_ref()),
                node.and_then(|node| node.pre_if.as_deref())
                    .or(Some("always()")),
            ),
            Phase::Post => (
                node.and_then(|node| node.post.as_ref()),
                node.and_then(|node| node.post_if.as_deref())
                    .or(Some("always()")),
            ),
        };
        if phase != Phase::Main && program.is_none() {
            return Ok(None);
        }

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
        if !scope.condition(condition)? {
            return Ok(None);
        }
        let work = match (&step.run, used, program) {
            (
                Run::Script {
                    text,
                    shell,
                    working_directory,
                },
                ..,
            ) => Work::Script {
                text: scope.interpolate(text)?,
                shell: *shell,
                working_directory: working_directory
                    .as_deref()
                    .map(|directory| scope.interpolate(directory))
                    .transpose()?,
            },
            (Run::Action { with, .. }, Some(used), Some(program)) => {
                show_action(&mut env, used, with, saved, &scope)?;
                Work::Node {
                    file: used.directory.join(program),
                }
            }
            // Every action is brought before the first step.
            (Run::Action { .. }, ..) => return Ok(None),
        };
        if !self.paths.is_empty() {
            let path = env
                .get("PATH")
                .cloned()
                .or_else(|| self.path.clone())
                .unwrap_or_default();
            let path = format!("{}:{path}", self.paths.join(":"));
            env.insert("PATH".to_owned(), path);
        }
        Ok(Some(Prepared { env, work }))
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
