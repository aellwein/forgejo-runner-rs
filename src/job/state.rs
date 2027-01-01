// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the steps of a job share and pass on to each other: the contexts and the environment.

use std::{mem, time::Duration};

use serde_json::{Map, Value, json};

use crate::{
    action::{Composite, Container, Runs, Source, Uses},
    expression::{ExpressionError, Hashes, Scope, Status},
    job::{
        actions::Used,
        files::Written,
        program::{Code, Picture},
    },
    report::{Outcome, Reporter},
    workflow::{Env, Job, Run, Step},
};

/// The condition of what runs before and after the steps, if its action has none.
const ALWAYS: Option<&str> = Some("always()");

pub(super) struct State {
    /// Holds secrets, so it must not be logged.
    contexts: Map<String, Value>,
    env: Env,
    /// The `PATH` of a step that sets none.
    path: Option<String>,
    /// Directories that steps added to `PATH`, the latest first.
    paths: Vec<String>,
    /// What `hashFiles` came to for the step that is being prepared.
    hashes: Hashes,
    /// The `steps` context.
    steps: Map<String, Value>,
    /// The inputs of a composite action, which its scripts get as variables.
    inputs: Env,
    /// What steps wrote for those that follow, to pass on to the level above.
    exported_env: Vec<(String, String)>,
    exported_paths: Vec<String>,
}

/// A step with its expressions evaluated.
pub(super) struct Prepared<'a> {
    pub(super) env: Env,
    pub(super) work: Work<'a>,
    /// The time that the step has of its own.
    pub(super) timeout: Option<Duration>,
}

pub(super) enum Work<'a> {
    Program(Code),
    Composite(Action<'a>),
    /// An action in the workspace that is still to be read.
    Local(String),
}

/// A composite action whose steps are to run.
pub(super) struct Action<'a> {
    pub(super) used: &'a Used,
    pub(super) composite: &'a Composite,
    /// What the steps see as their inputs.
    pub(super) inputs: Env,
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

/// The inputs of an action by their names: what the step gives it, and the defaults.
fn inputs_of(used: &Used, with: &Env, scope: &Scope<'_>) -> Result<Env, ExpressionError> {
    let mut inputs = scope.interpolate_values(with)?;
    for (name, input) in &used.manifest.inputs {
        let variable = input_variable(name);
        if let Some(default) = &input.default
            && !with.keys().any(|given| input_variable(given) == variable)
        {
            inputs.insert(name.clone(), scope.interpolate(default)?);
        }
    }
    Ok(inputs)
}

fn input_variables(inputs: &Env) -> impl Iterator<Item = (String, String)> {
    inputs
        .iter()
        .map(|(name, value)| (input_variable(name), value.clone()))
}

/// Adds where an action is.
fn show_origin(env: &mut Env, used: &Used) {
    let directory = used.directory.display().to_string();
    env.insert("GITHUB_ACTION_PATH".to_owned(), directory);
    if let Uses::Repository(reference) = &used.uses {
        let repository = format!("{}/{}", reference.owner, reference.repository);
        env.insert("GITHUB_ACTION_REPOSITORY".to_owned(), repository);
        env.insert("GITHUB_ACTION_REF".to_owned(), reference.git_ref.clone());
    }
}

/// Adds what a JavaScript action gets: its inputs, what its earlier programs saved, and where it
/// is.
fn show_action(env: &mut Env, used: &Used, inputs: &Env, saved: &Env) {
    env.extend(input_variables(inputs));
    for (name, value) in saved {
        env.insert(format!("STATE_{name}"), value.clone());
    }
    show_origin(env, used);
}

fn result_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Success => "success",
        Outcome::Failure => "failure",
        Outcome::Cancelled => "cancelled",
        Outcome::Skipped => "skipped",
    }
}

/// Splits `args` of a step into words, as a shell would.
fn split(line: &str) -> Result<Vec<String>, ExpressionError> {
    shlex::split(line).ok_or_else(|| ExpressionError::Quote(line.to_owned()))
}

/// What a step runs in the container of its action. It is asked only for the phases for which the
/// action has something.
fn container_code(
    used: &Used,
    container: &Container,
    phase: Phase,
    inputs: &Env,
    env: &mut Env,
    scope: &Scope<'_>,
) -> Result<Code, ExpressionError> {
    // The expressions of the action see its inputs.
    let mut contexts = scope.contexts.clone();
    contexts.insert("inputs".to_owned(), json!(inputs));
    let scope = Scope {
        contexts: &contexts,
        status: scope.status,
        hashes: scope.hashes,
    };
    env.extend(scope.interpolate_values(&container.env)?);
    let given = |name: &str| inputs.get(name).filter(|value| !value.is_empty());
    let entrypoint = match phase {
        Phase::Pre => container.pre.clone(),
        Phase::Main => given("entrypoint")
            .or(container.entrypoint.as_ref())
            .cloned(),
        Phase::Post => container.post.clone(),
    };
    let arguments = match given("args") {
        Some(line) => split(line)?,
        None => container
            .args
            .iter()
            .map(|argument| scope.interpolate(argument))
            .collect::<Result<_, _>>()?,
    };
    Ok(Code::Container {
        image: match &container.image {
            Source::Image(image) => Picture::Ready(image.name().to_owned()),
            Source::Dockerfile(path) => Picture::Built {
                directory: used.directory.clone(),
                dockerfile: path.clone(),
                action: used.uses.to_string(),
            },
        },
        entrypoint,
        arguments,
    })
}

/// What the status functions say in a job that stands at `outcome`.
fn status_of(outcome: Outcome) -> Status {
    match outcome {
        Outcome::Success | Outcome::Skipped => Status::Success,
        Outcome::Failure => Status::Failure,
        Outcome::Cancelled => Status::Cancelled,
    }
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
            hashes: Hashes::new(),
            steps: Map::new(),
            inputs: Env::new(),
            exported_env: Vec::new(),
            exported_paths: Vec::new(),
        };
        for level in [&job.workflow_env, &job.env] {
            let mut env = state.env.clone();
            state.show_env(&env);
            env.extend(level.evaluate(&state.scope(Status::Success))?);
            state.env = env;
        }
        Ok(state)
    }

    fn scope(&self, status: Status) -> Scope<'_> {
        Scope {
            contexts: &self.contexts,
            status,
            hashes: None,
        }
    }

    /// The scope of a step, which can ask for the hashes of files.
    fn step_scope(&self, status: Status) -> Scope<'_> {
        Scope {
            hashes: Some(&self.hashes),
            ..self.scope(status)
        }
    }

    /// Keeps what `hashFiles(patterns)` came to.
    pub(super) fn hashed(&mut self, patterns: Vec<String>, hash: String) {
        self.hashes.insert(patterns, hash);
    }

    /// Forgets the hashes, as the files may change.
    pub(super) fn forget_hashes(&mut self) {
        self.hashes.clear();
    }

    /// Makes `env` the `env` context.
    fn show_env(&mut self, env: &Env) {
        self.contexts.insert("env".to_owned(), json!(env));
    }

    /// Evaluates the `phase` of a step of a job or composite action that stands at `outcome`.
    /// `used` is its action, if it uses one, and `saved` what that kept. `None` if there is
    /// nothing to run, as the condition is false or the action has nothing for the phase.
    pub(super) fn prepare<'a>(
        &mut self,
        step: &Step,
        used: Option<&'a Used>,
        phase: Phase,
        saved: &Env,
        outcome: Outcome,
    ) -> Result<Option<Prepared<'a>>, ExpressionError> {
        let runs = used.map(|used| &used.manifest.runs);
        // What runs before and after the steps does so unless its action says otherwise.
        let condition = match (phase, runs) {
            (Phase::Main, _) => step.condition.as_deref(),
            (Phase::Pre, Some(Runs::Node(node))) => node.pre_if.as_deref().or(ALWAYS),
            (Phase::Post, Some(Runs::Node(node))) => node.post_if.as_deref().or(ALWAYS),
            (Phase::Pre, Some(Runs::Container(run))) => run.pre_if.as_deref().or(ALWAYS),
            (Phase::Post, Some(Runs::Container(run))) => run.post_if.as_deref().or(ALWAYS),
            (Phase::Pre | Phase::Post, _) => ALWAYS,
        };
        let nothing = match phase {
            Phase::Main => false,
            Phase::Pre => !used.is_some_and(Used::has_pre),
            Phase::Post => !used.is_some_and(Used::has_post),
        };
        if nothing {
            return Ok(None);
        }

        let status = status_of(outcome);
        self.contexts
            .insert("steps".to_owned(), self.steps.clone().into());
        let job = self.contexts.entry("job").or_insert_with(|| json!({}));
        job["status"] = result_name(outcome).into();
        // The condition sees the environment of the step.
        let mut env = self.env.clone();
        self.show_env(&env);
        env.extend(step.env.evaluate(&self.step_scope(status))?);
        self.show_env(&env);
        let scope = self.step_scope(status);
        if !scope.condition(condition)? {
            return Ok(None);
        }
        let work = match (&step.run, used) {
            (
                Run::Script {
                    text,
                    shell,
                    working_directory,
                },
                _,
            ) => {
                env.extend(input_variables(&self.inputs));
                Work::Program(Code::Script {
                    text: scope.interpolate(text)?,
                    shell: shell.clone(),
                    working_directory: working_directory
                        .as_deref()
                        .map(|directory| scope.interpolate(directory))
                        .transpose()?,
                })
            }
            (Run::Action { with, .. }, Some(used)) => {
                let inputs = inputs_of(used, with, &scope)?;
                match &used.manifest.runs {
                    Runs::Composite(composite) => Work::Composite(Action {
                        used,
                        composite,
                        inputs,
                    }),
                    Runs::Container(container) => {
                        show_action(&mut env, used, &inputs, saved);
                        let code =
                            container_code(used, container, phase, &inputs, &mut env, &scope)?;
                        Work::Program(code)
                    }
                    Runs::Node(node) => {
                        let file = match phase {
                            Phase::Pre => node.pre.as_ref(),
                            Phase::Main => Some(&node.main),
                            Phase::Post => node.post.as_ref(),
                        };
                        let Some(file) = file else { return Ok(None) };
                        show_action(&mut env, used, &inputs, saved);
                        Work::Program(Code::Node {
                            file: used.directory.join(file),
                        })
                    }
                }
            }
            (
                Run::Action {
                    uses: Uses::Local(path),
                    ..
                },
                None,
            ) => Work::Local(path.clone()),
            // The other actions are fetched before the first step.
            (Run::Action { .. }, None) => return Ok(None),
        };
        // The steps of a composite action add the paths themselves.
        let own_path = matches!(&work, Work::Program(Code::Container { .. }));
        if !self.paths.is_empty() && matches!(work, Work::Program(_)) && !own_path {
            let path = env
                .get("PATH")
                .cloned()
                .or_else(|| self.path.clone())
                .unwrap_or_default();
            let path = format!("{}:{path}", self.paths.join(":"));
            env.insert("PATH".to_owned(), path);
        }
        let timeout = step.timeout.as_ref();
        let timeout = timeout
            .map(|limit| limit.limit(&self.step_scope(status)))
            .transpose()?
            .flatten();
        Ok(Some(Prepared { env, work, timeout }))
    }

    /// The state for the steps of the composite action `used`, which start with `env` and have
    /// run `steps` so far. They see its `inputs` and no secrets.
    pub(super) fn enter(
        &self,
        mut env: Env,
        inputs: &Env,
        used: &Used,
        steps: Map<String, Value>,
    ) -> Self {
        let mut contexts = self.contexts.clone();
        contexts.insert("inputs".to_owned(), json!(inputs));
        contexts.insert("secrets".to_owned(), json!({}));
        for name in ["github", "forgejo"] {
            if let Some(Value::Object(context)) = contexts.get_mut(name) {
                let directory = used.directory.display().to_string();
                context.insert("action_path".to_owned(), directory.into());
            }
        }
        show_origin(&mut env, used);
        Self {
            hashes: Hashes::new(),
            contexts,
            env,
            path: self.path.clone(),
            paths: self.paths.clone(),
            steps,
            inputs: inputs.clone(),
            exported_env: Vec::new(),
            exported_paths: Vec::new(),
        }
    }

    /// Takes over what the steps of a composite action wrote for those that follow, and returns
    /// its `steps` context.
    pub(super) fn leave(&mut self, mut inner: Self) -> Map<String, Value> {
        for path in mem::take(&mut inner.exported_paths) {
            self.add_path(path);
        }
        for (name, value) in mem::take(&mut inner.exported_env) {
            self.export(name, value);
        }
        inner.steps
    }

    fn add_path(&mut self, path: String) {
        self.exported_paths.push(path.clone());
        self.paths.insert(0, path);
    }

    fn export(&mut self, name: String, value: String) {
        self.exported_env.push((name.clone(), value.clone()));
        self.env.insert(name, value);
    }

    /// Takes over the environment and the paths that a step wrote.
    pub(super) fn apply(&mut self, written: Written, reporter: &mut Reporter<'_>) {
        for path in written.paths {
            self.add_path(path);
        }
        for (name, value) in written.env {
            // These describe the job, which a step cannot change.
            if name.starts_with("GITHUB_") || name.starts_with("FORGEJO_") {
                reporter.log(format!(
                    "{name} is set by the runner and cannot be changed."
                ));
            } else {
                self.export(name, value);
            }
        }
    }

    /// What a step that came to `outcome` counts as, which `continue-on-error` can change.
    pub(super) fn conclusion(
        &self,
        step: &Step,
        outcome: Outcome,
        reporter: &mut Reporter<'_>,
    ) -> Outcome {
        if outcome != Outcome::Failure {
            return outcome;
        }
        match step
            .continue_on_error
            .is_set(&self.step_scope(status_of(outcome)))
        {
            Ok(true) => Outcome::Success,
            Ok(false) => outcome,
            Err(error) => {
                reporter.log(format!("Cannot evaluate `continue-on-error`: {error}."));
                outcome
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
