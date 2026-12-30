// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The job of a task, parsed from its workflow. Only what can be run faithfully is accepted:
//! anything else is an error, so that no condition or setting is silently ignored.

mod call;
mod container;
mod deferred;
mod service;
mod strategy;

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::action::Uses;

pub use self::{
    container::JobContainer,
    deferred::{Deferred, Variables},
    service::Service,
    strategy::Strategy,
};
use self::{
    container::RawContainer,
    deferred::{flag, time_limit},
    service::RawService,
    strategy::RawStrategy,
};

pub type Env = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// `bash` if there is one, `sh` otherwise.
    Default,
    Bash,
    Sh,
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    Script {
        text: String,
        shell: Shell,
        working_directory: Option<String>,
    },
    Action {
        uses: Uses,
        /// The inputs of the action.
        with: Env,
    },
}

/// A step. Its values may hold expressions, which are evaluated when it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: Option<String>,
    pub condition: Option<String>,
    pub run: Run,
    /// The environment of the step alone.
    pub env: Variables,
    pub timeout: Option<Deferred<Duration>>,
    pub continue_on_error: Deferred<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub condition: Option<String>,
    pub runs_on: Vec<String>,
    pub workflow_env: Variables,
    pub env: Variables,
    pub outputs: Env,
    pub steps: Vec<Step>,
    pub timeout: Option<Deferred<Duration>>,
    pub strategy: Strategy,
    pub services: Vec<Service>,
    pub container: Option<JobContainer>,
    /// What a called workflow was given, see [`Job::show_call_inputs`].
    pub call_inputs: Map<String, Value>,
}

#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error("cannot read the workflow: {0}")]
    Yaml(#[from] Box<serde_saphyr::Error>),
    #[error("the workflow must hold exactly one job")]
    JobCount,
    #[error("Forgejo did not expand the workflow that this job calls; remove its `runs-on`")]
    Unexpanded,
    #[error("{0} is not supported yet")]
    Unsupported(String),
}

#[derive(Deserialize)]
struct RawWorkflow {
    #[serde(default)]
    on: Value,
    #[serde(default)]
    env: Variables,
    #[serde(default)]
    defaults: RawDefaults,
    jobs: BTreeMap<String, RawJob>,
}

#[derive(Deserialize, Default)]
struct RawDefaults {
    #[serde(default)]
    run: RawRunDefaults,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
struct RawRunDefaults {
    shell: Option<String>,
    working_directory: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RawJob {
    runs_on: OneOrMany,
    #[serde(default)]
    env: Variables,
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    steps: Vec<RawStep>,
    timeout_minutes: Option<Value>,
    #[serde(rename = "if")]
    condition: Option<String>,
    #[serde(default)]
    outputs: Env,
    #[serde(default)]
    strategy: RawStrategy,
    #[serde(default)]
    services: BTreeMap<String, RawService>,
    container: Option<RawContainer>,
    // These do not change how the steps run.
    #[serde(rename = "name")]
    _name: Option<IgnoredAny>,
    #[serde(rename = "needs")]
    _needs: Option<IgnoredAny>,
    #[serde(rename = "permissions")]
    _permissions: Option<IgnoredAny>,
    #[serde(rename = "concurrency")]
    _concurrency: Option<IgnoredAny>,
    // The server reads it, and gives such a job what it needs to ask for a token.
    #[serde(rename = "enable-openid-connect")]
    _enable_openid_connect: Option<IgnoredAny>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct RawStep {
    run: Option<String>,
    uses: Option<String>,
    #[serde(default)]
    with: Env,
    shell: Option<String>,
    #[serde(default)]
    env: Variables,
    working_directory: Option<String>,
    timeout_minutes: Option<Value>,
    continue_on_error: Option<Value>,
    id: Option<String>,
    #[serde(rename = "if")]
    condition: Option<String>,
    #[serde(rename = "name")]
    _name: Option<IgnoredAny>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

fn unsupported(what: &str) -> WorkflowError {
    WorkflowError::Unsupported(what.to_owned())
}

fn refuse_keys(what: &str, keys: &BTreeMap<String, IgnoredAny>) -> Result<(), WorkflowError> {
    match keys.keys().next() {
        Some(key) => Err(WorkflowError::Unsupported(format!("`{key}` of a {what}"))),
        None => Ok(()),
    }
}

impl Step {
    /// Reads a step, with the `shell` and `working_directory` of those that set none.
    pub(crate) fn read(
        step: RawStep,
        shell: Option<&str>,
        working_directory: Option<&str>,
    ) -> Result<Self, WorkflowError> {
        refuse_keys("step", &step.other)?;
        let run = match (step.run, step.uses) {
            (Some(text), None) => {
                if !step.with.is_empty() {
                    return Err(unsupported("`with` of a step with `run`"));
                }
                let shell = match step.shell.as_deref().or(shell) {
                    None => Shell::Default,
                    Some("bash") => Shell::Bash,
                    Some("sh") => Shell::Sh,
                    Some(other) => return Err(unsupported(&format!("the shell {other:?}"))),
                };
                let working_directory = step
                    .working_directory
                    .or_else(|| working_directory.map(str::to_owned));
                Run::Script {
                    text,
                    shell,
                    working_directory,
                }
            }
            (None, Some(uses)) => {
                if step.shell.is_some() || step.working_directory.is_some() {
                    return Err(unsupported("`shell` or `working-directory` with `uses`"));
                }
                let uses =
                    Uses::parse(&uses).ok_or_else(|| unsupported(&format!("`uses: {uses}`")))?;
                Run::Action {
                    uses,
                    with: step.with,
                }
            }
            _ => return Err(unsupported("a step without one of `run` and `uses`")),
        };
        Ok(Self {
            id: step.id,
            condition: step.condition,
            run,
            env: step.env,
            timeout: time_limit(step.timeout_minutes)?,
            continue_on_error: flag(step.continue_on_error)?,
        })
    }
}

impl Job {
    /// Reads the job from the workflow of a task.
    ///
    /// # Errors
    ///
    /// Fails if the workflow cannot be read or asks for something that is not supported.
    pub fn parse(workflow: &str) -> Result<Self, WorkflowError> {
        let workflow: RawWorkflow = serde_saphyr::from_str(workflow).map_err(Box::new)?;
        let mut jobs = workflow.jobs.into_values();
        let (Some(job), None) = (jobs.next(), jobs.next()) else {
            return Err(WorkflowError::JobCount);
        };
        if job.other.contains_key("uses") {
            return Err(WorkflowError::Unexpanded);
        }
        refuse_keys("job", &job.other)?;

        let shell = job.defaults.run.shell.or(workflow.defaults.run.shell);
        let working_directory = job
            .defaults
            .run
            .working_directory
            .or(workflow.defaults.run.working_directory);

        let steps = job
            .steps
            .into_iter()
            .map(|step| Step::read(step, shell.as_deref(), working_directory.as_deref()))
            .collect::<Result<Vec<_>, _>>()?;

        let services = job.services.into_iter();
        let services = services.map(|(id, service)| service.read(id));
        let services = services.collect::<Result<_, _>>();

        Ok(Self {
            condition: job.condition,
            runs_on: match job.runs_on {
                OneOrMany::One(label) => vec![label],
                OneOrMany::Many(labels) => labels,
            },
            workflow_env: workflow.env,
            env: job.env,
            outputs: job.outputs,
            steps,
            timeout: time_limit(job.timeout_minutes)?,
            strategy: job.strategy.read()?,
            services: services?,
            container: job.container.map(RawContainer::read).transpose()?,
            call_inputs: call::inputs(&workflow.on),
        })
    }

    /// Puts the values that the job of a called workflow was given into the `inputs` context.
    pub fn show_call_inputs(&self, contexts: &mut Map<String, Value>) {
        let called = contexts
            .get("github")
            .and_then(|github| github.get("event_name"))
            .is_some_and(|event| event == "workflow_call");
        // Other triggers declare defaults that must not replace what the event says.
        if !called {
            return;
        }
        let mut inputs = match contexts.remove("inputs") {
            Some(Value::Object(inputs)) => inputs,
            _ => Map::new(),
        };
        inputs.extend(self.call_inputs.clone());
        contexts.insert("inputs".to_owned(), inputs.into());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(job: &str) -> Result<Job, WorkflowError> {
        Job::parse(&format!("on: push\njobs:\n  test:\n{job}"))
    }

    /// The server writes them as strings, whatever the workflow says.
    #[test]
    fn reads_time_limits_as_the_server_sends_them() {
        for (limit, minutes) in [("2", 2), (r#""2""#, 2), ("'30'", 30)] {
            let job = parse(&format!(
                "    runs-on: a\n    timeout-minutes: {limit}\n    \
                 steps: [{{ run: x, timeout-minutes: {limit} }}]"
            ))
            .unwrap();
            let expected = Some(Deferred::Known(Duration::from_secs(minutes * 60)));
            assert_eq!(job.timeout, expected);
            assert_eq!(job.steps[0].timeout, expected);
        }
        for bad in ["soon", r#""-1""#, "1.5"] {
            for job in [
                format!("    runs-on: a\n    timeout-minutes: {bad}\n    steps: []"),
                format!("    runs-on: a\n    steps: [{{ run: x, timeout-minutes: '{bad}' }}]"),
            ] {
                assert!(
                    matches!(parse(&job), Err(WorkflowError::Unsupported(_))),
                    "{job}"
                );
            }
        }
    }

    #[test]
    fn merges_the_settings_of_workflow_job_and_step() {
        let job = Job::parse(
            r#"
env: { A: workflow, B: workflow, N: 1, T: true }
defaults: { run: { shell: sh, working-directory: outer } }
jobs:
  test:
    name: Test
    runs-on: [rs-test]
    timeout-minutes: 2
    env: { B: job, C: job }
    steps:
      - run: echo one
      - name: two
        run: echo two
        shell: bash
        working-directory: inner
        continue-on-error: true
        timeout-minutes: 1
        env: { C: step }
"#,
        )
        .unwrap();
        assert_eq!(job.runs_on, ["rs-test"]);
        assert_eq!(job.timeout, Some(Deferred::Known(Duration::from_secs(120))));
        let [one, two] = job.steps.as_slice() else {
            panic!("two steps");
        };
        let script = |text: &str, shell, directory: &str| Run::Script {
            text: text.to_owned(),
            shell,
            working_directory: Some(directory.to_owned()),
        };
        assert_eq!(one.run, script("echo one", Shell::Sh, "outer"));
        let map = |pairs: &[(&str, &str)]| {
            let pairs = pairs.iter();
            let pairs = pairs.map(|&(name, value)| (name.to_owned(), value.to_owned()));
            Variables::Map(pairs.collect())
        };
        assert_eq!(job.env, map(&[("B", "job"), ("C", "job")]));
        let workflow = [
            ("A", "workflow"),
            ("B", "workflow"),
            ("N", "1"),
            ("T", "true"),
        ];
        assert_eq!(job.workflow_env, map(&workflow));
        assert_eq!(one.env, Variables::default());
        assert_eq!(two.run, script("echo two", Shell::Bash, "inner"));
        assert_eq!(two.env, map(&[("C", "step")]));
        assert_eq!(two.continue_on_error, Deferred::Known(true));
        assert_eq!(one.continue_on_error, Deferred::Known(false));
        assert_eq!(two.timeout, Some(Deferred::Known(Duration::from_secs(60))));
    }

    #[test]
    fn keeps_conditions_and_outputs_to_evaluate_later() {
        let job = parse(
            "    runs-on: a\n    if: false\n    outputs: { o: '${{ steps.s.outputs.o }}' }\n    \
             steps: [{ id: s, if: always(), run: x }]",
        )
        .unwrap();
        assert_eq!(job.condition.as_deref(), Some("false"));
        assert_eq!(job.outputs["o"], "${{ steps.s.outputs.o }}");
        assert_eq!(job.steps[0].id.as_deref(), Some("s"));
        assert_eq!(job.steps[0].condition.as_deref(), Some("always()"));
    }

    #[test]
    fn reads_steps_that_use_actions() {
        let job = parse(
            "    runs-on: a\n    steps: [{ uses: actions/checkout@v4, with: { fetch-depth: 0 } }]",
        )
        .unwrap();
        let action = Run::Action {
            uses: Uses::parse("actions/checkout@v4").unwrap(),
            with: Env::from([("fetch-depth".to_owned(), "0".to_owned())]),
        };
        assert_eq!(job.steps[0].run, action);
    }

    #[test]
    fn accepts_a_job_that_asks_for_openid_connect() {
        let job = "    runs-on: a\n    enable-openid-connect: true\n    steps: [{ run: x }]";

        assert!(parse(job).is_ok());
    }

    #[test]
    fn shows_what_a_called_workflow_was_given() {
        let job = Job::parse(
            "on: { workflow_call: { inputs: { a: { type: string, default: given } } } }
jobs: { test: { runs-on: a, steps: [{ run: x }] } }",
        )
        .unwrap();
        for (event, before, after) in [
            (
                "workflow_call",
                json!({ "a": "event", "b": 1 }),
                json!({ "a": "given", "b": 1 }),
            ),
            ("workflow_call", Value::Null, json!({ "a": "given" })),
            (
                "workflow_dispatch",
                json!({ "a": "event" }),
                json!({ "a": "event" }),
            ),
        ] {
            let mut contexts = Map::new();
            contexts.insert("github".to_owned(), json!({ "event_name": event }));
            contexts.insert("inputs".to_owned(), before);

            job.show_call_inputs(&mut contexts);

            assert_eq!(contexts["inputs"], after, "{event}");
        }
    }

    #[test]
    fn says_that_a_called_workflow_was_not_expanded() {
        let read = parse("    runs-on: a\n    uses: ./w.yml\n    secrets: inherit");

        assert!(matches!(read, Err(WorkflowError::Unexpanded)));
    }

    #[test]
    fn refuses_what_it_would_get_wrong() {
        for job in [
            "    runs-on: a\n    container: { image: b, volumes: [c] }\n    steps: [{ run: x }]",
            "    runs-on: a\n    strategy: { matrix: { os: [a, b] } }\n    steps: [{ run: x }]",
            "    runs-on: a\n    steps: [{ uses: ../local }]",
            "    runs-on: a\n    steps: [{ uses: a/b@v1, run: x }]",
            "    runs-on: a\n    steps: [{ uses: a/b@v1, shell: sh }]",
            "    runs-on: a\n    steps: [{ run: x, with: { a: b } }]",
            "    runs-on: a\n    steps: [{ run: x, shell: python }]",
        ] {
            assert!(
                matches!(parse(job), Err(WorkflowError::Unsupported(_))),
                "{job}"
            );
        }
        assert!(matches!(
            Job::parse("jobs: {}"),
            Err(WorkflowError::JobCount)
        ));
        assert!(matches!(Job::parse("]"), Err(WorkflowError::Yaml(_))));
    }
}
