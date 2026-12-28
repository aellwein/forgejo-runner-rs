//! The job of a task, parsed from its workflow. Only what can be run faithfully is accepted:
//! anything else is an error, so that no condition or setting is silently ignored.

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, de::IgnoredAny};
use thiserror::Error;

pub type Env = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// `bash` if there is one, `sh` otherwise.
    Default,
    Bash,
    Sh,
}

/// A step. Its values may hold expressions, which are evaluated when it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: Option<String>,
    pub condition: Option<String>,
    pub script: String,
    pub shell: Shell,
    /// The environment of the step alone.
    pub env: Env,
    pub working_directory: Option<String>,
    pub timeout: Option<Duration>,
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub condition: Option<String>,
    pub runs_on: Vec<String>,
    pub workflow_env: Env,
    pub env: Env,
    pub outputs: Env,
    pub steps: Vec<Step>,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error("cannot read the workflow: {0}")]
    Yaml(#[from] Box<serde_saphyr::Error>),
    #[error("the workflow must hold exactly one job")]
    JobCount,
    #[error("{0} is not supported yet")]
    Unsupported(String),
}

#[derive(Deserialize)]
struct RawWorkflow {
    #[serde(default)]
    env: Env,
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
    env: Env,
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    steps: Vec<RawStep>,
    timeout_minutes: Option<u64>,
    #[serde(rename = "if")]
    condition: Option<String>,
    #[serde(default)]
    outputs: Env,
    // These do not change how the steps run.
    #[serde(rename = "name")]
    _name: Option<IgnoredAny>,
    #[serde(rename = "needs")]
    _needs: Option<IgnoredAny>,
    #[serde(rename = "permissions")]
    _permissions: Option<IgnoredAny>,
    #[serde(rename = "concurrency")]
    _concurrency: Option<IgnoredAny>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RawStep {
    run: Option<String>,
    shell: Option<String>,
    #[serde(default)]
    env: Env,
    working_directory: Option<String>,
    timeout_minutes: Option<u64>,
    #[serde(default)]
    continue_on_error: bool,
    id: Option<String>,
    #[serde(rename = "if")]
    condition: Option<String>,
    #[serde(rename = "name")]
    _name: Option<IgnoredAny>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

fn minutes(minutes: u64) -> Duration {
    Duration::from_secs(minutes.saturating_mul(60))
}

fn refuse_keys(what: &str, keys: &BTreeMap<String, IgnoredAny>) -> Result<(), WorkflowError> {
    match keys.keys().next() {
        Some(key) => Err(WorkflowError::Unsupported(format!("`{key}` of a {what}"))),
        None => Ok(()),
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
            .map(|step| {
                refuse_keys("step", &step.other)?;
                let script = step
                    .run
                    .ok_or_else(|| WorkflowError::Unsupported("a step without `run`".to_owned()))?;
                let shell = match step.shell.as_deref().or(shell.as_deref()) {
                    None => Shell::Default,
                    Some("bash") => Shell::Bash,
                    Some("sh") => Shell::Sh,
                    Some(other) => {
                        return Err(WorkflowError::Unsupported(format!("the shell {other:?}")));
                    }
                };
                Ok(Step {
                    id: step.id,
                    condition: step.condition,
                    script,
                    shell,
                    env: step.env,
                    working_directory: step.working_directory.or_else(|| working_directory.clone()),
                    timeout: step.timeout_minutes.map(minutes),
                    continue_on_error: step.continue_on_error,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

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
            timeout: job.timeout_minutes.map(minutes),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(job: &str) -> Result<Job, WorkflowError> {
        Job::parse(&format!("on: push\njobs:\n  test:\n{job}"))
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
        assert_eq!(job.timeout, Some(Duration::from_secs(120)));
        let [one, two] = job.steps.as_slice() else {
            panic!("two steps");
        };
        assert_eq!(one.shell, Shell::Sh);
        assert_eq!(one.working_directory.as_deref(), Some("outer"));
        assert_eq!(job.env["B"], "job");
        assert_eq!(job.workflow_env["N"], "1");
        assert_eq!(job.workflow_env["T"], "true");
        assert!(one.env.is_empty());
        assert_eq!(two.shell, Shell::Bash);
        assert_eq!(two.working_directory.as_deref(), Some("inner"));
        assert_eq!(two.env["C"], "step");
        assert!(two.continue_on_error && !one.continue_on_error);
        assert_eq!(two.timeout, Some(Duration::from_secs(60)));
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
    fn refuses_what_it_would_get_wrong() {
        for job in [
            "    runs-on: a\n    container: alpine\n    steps: [{ run: x }]",
            "    runs-on: a\n    strategy: {}\n    steps: [{ run: x }]",
            "    runs-on: a\n    steps: [{ uses: actions/checkout@v4 }]",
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
