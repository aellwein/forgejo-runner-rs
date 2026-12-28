//! Runs jobs with real shell scripts on the host, against a server that records the reports.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use forgejo_runner::{
    client::Client,
    config::{self, Config},
    job::Settings,
    poll::Poller,
    proto::runner::{
        FetchTaskResponse, Result as TaskResult, Task, TaskState, UpdateLogRequest,
        UpdateLogResponse, UpdateTaskRequest, UpdateTaskResponse,
    },
};
use prost::Message;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

const FETCH: &str = "/api/actions/runner.v1.RunnerService/FetchTask";
const LOG: &str = "/api/actions/runner.v1.RunnerService/UpdateLog";
const UPDATE: &str = "/api/actions/runner.v1.RunnerService/UpdateTask";

struct Report {
    lines: Vec<String>,
    state: TaskState,
    work_dir: PathBuf,
}

impl Report {
    fn result(&self) -> TaskResult {
        self.state.result()
    }

    fn steps(&self) -> Vec<TaskResult> {
        self.state.steps.iter().map(|step| step.result()).collect()
    }

    /// The lines that the step `index` wrote.
    fn log_of(&self, index: usize) -> &[String] {
        let step = &self.state.steps[index];
        let start = usize::try_from(step.log_index).unwrap();
        &self.lines[start..start + usize::try_from(step.log_length).unwrap()]
    }
}

fn protobuf(message: &impl Message) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(message.encode_to_vec())
}

/// Runs the job `job`, written as the body of a YAML mapping, and returns what was reported.
/// The server answers reports of the running task with `server_result`.
async fn run_job(name: &str, job: &str, timeout: Duration, server_result: TaskResult) -> Report {
    let server = MockServer::start().await;
    let payload = format!("on: push\njobs:\n  test:\n{job}");
    let task = Task {
        id: 7,
        workflow_payload: Some(payload.into()),
        ..Task::default()
    };
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse {
            task: Some(task),
            ..FetchTaskResponse::default()
        }))
        .mount(&server)
        .await;
    Mock::given(path(LOG))
        .respond_with(|request: &Request| {
            let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
            protobuf(&UpdateLogResponse {
                ack_index: sent.index + i64::try_from(sent.rows.len()).unwrap(),
            })
        })
        .mount(&server)
        .await;
    Mock::given(path(UPDATE))
        .respond_with(protobuf(&UpdateTaskResponse {
            state: Some(TaskState {
                result: server_result.into(),
                ..TaskState::default()
            }),
            ..UpdateTaskResponse::default()
        }))
        .mount(&server)
        .await;

    let work_dir = std::env::temp_dir().join(format!("runner-test-{name}-{}", std::process::id()));
    let config = Config::load(|variable| {
        Some(match variable {
            config::URL => server.uri(),
            config::UUID => "c9e50be9-a7c3-4aee-ba35-624c4ff8c519".to_owned(),
            config::TOKEN => "not-a-real-token".to_owned(),
            config::LABELS => "test:host,boxed:docker".to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    let settings = Settings {
        labels: config.labels.clone(),
        work_dir: work_dir.clone(),
        timeout,
        report_interval: Duration::from_millis(50),
    };
    let mut poller = Poller::new(
        Client::new(&config).unwrap(),
        Duration::from_millis(1),
        settings,
    );
    assert!(poller.poll_once().await.unwrap());

    let requests = server.received_requests().await.unwrap();
    let mut lines = Vec::new();
    for request in requests.iter().filter(|request| request.url.path() == LOG) {
        let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
        lines.truncate(usize::try_from(sent.index).unwrap());
        lines.extend(sent.rows.into_iter().map(|row| row.content));
    }
    let state = requests
        .iter()
        .rfind(|request| request.url.path() == UPDATE)
        .map(|request| UpdateTaskRequest::decode(request.body.as_slice()).unwrap())
        .and_then(|request| request.state)
        .unwrap();
    Report {
        lines,
        state,
        work_dir,
    }
}

async fn run(name: &str, job: &str) -> Report {
    run_job(name, job, Duration::from_secs(30), TaskResult::Unspecified).await
}

#[tokio::test]
async fn runs_the_steps_and_reports_each_one() {
    let report = run(
        "steps",
        r#"    runs-on: test
    env: { GREETING: hello }
    steps:
      - run: |
          echo "$GREETING" > file
          echo to-stderr >&2
          echo "$CI"
      - run: cat file; env
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success);
    assert_eq!(report.steps(), [TaskResult::Success, TaskResult::Success]);
    assert_eq!(report.log_of(0), ["to-stderr", "true"]);
    let environment = report.log_of(1);
    assert_eq!(environment[0], "hello", "the steps share the workspace");
    // The tests run with variables of cargo, which stand for the secrets of the runner.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(!environment.iter().any(|line| line.starts_with("CARGO")));
    assert!(
        !report.work_dir.join("7").exists(),
        "the workspace is removed"
    );
}

#[tokio::test]
async fn skips_the_steps_after_a_failure() {
    let report = run(
        "failure",
        r#"    runs-on: [test]
    steps:
      - run: exit 3
        continue-on-error: true
      - run: |
          false
          echo not-reached
      - run: echo skipped
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(
        report.steps(),
        [
            TaskResult::Failure,
            TaskResult::Failure,
            TaskResult::Skipped
        ]
    );
    assert!(!report.lines.iter().any(|line| line == "not-reached"));
}

#[tokio::test]
async fn stops_a_job_that_takes_too_long() {
    let started = Instant::now();
    let report = run_job(
        "timeout",
        "    runs-on: test\n    steps: [{ run: sleep 60 }, { run: echo after }]\n",
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(report.steps(), [TaskResult::Failure, TaskResult::Skipped]);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Timed out"))
    );
}

#[tokio::test]
async fn stops_a_job_that_the_server_cancels() {
    let started = Instant::now();
    let report = run_job(
        "cancel",
        "    runs-on: test\n    steps: [{ run: sleep 60 }, { run: echo after }]\n",
        Duration::from_secs(120),
        TaskResult::Cancelled,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Cancelled);
    assert_eq!(
        report.steps(),
        [TaskResult::Cancelled, TaskResult::Cancelled]
    );
}

#[tokio::test]
async fn keeps_background_processes_until_the_job_ends() {
    let started = Instant::now();
    let report = run(
        "background",
        r#"    runs-on: test
    steps:
      - run: |
          sleep 60 &
          echo $! > pid
          echo $!
      - run: kill -0 "$(cat pid)" && echo alive
"#,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Success);
    assert_eq!(report.log_of(1), ["alive"]);
    let pid = &report.log_of(0)[0];
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    // The kill at the end of the job takes a moment to have its effect.
    for _ in 0..500 {
        if !alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive(), "the job left a process behind");
}

#[tokio::test]
async fn honours_the_shell_and_the_working_directory() {
    let report = run(
        "shells",
        r#"    runs-on: test
    steps:
      - run: mkdir inner && echo found > inner/file
        shell: sh
      - run: cat file; false | true
        shell: bash
        working-directory: inner
        continue-on-error: true
      - run: x
        working-directory: missing
"#,
    )
    .await;

    assert_eq!(
        report.steps(),
        [
            TaskResult::Success,
            TaskResult::Failure,
            TaskResult::Failure
        ]
    );
    assert_eq!(report.log_of(1), ["found"]);
    assert!(report.log_of(2)[0].starts_with("Cannot run the step"));
}

#[tokio::test]
async fn keeps_what_a_step_writes_while_it_is_stopped() {
    let report = run_job(
        "last-words",
        r#"    runs-on: test
    steps:
      - run: |
          trap 'sleep 0.2; echo stopping; exit 1' TERM
          sleep 60 & wait
"#,
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(report.log_of(0).iter().any(|line| line == "stopping"));
}

#[tokio::test]
async fn kills_a_step_that_does_not_stop() {
    let started = Instant::now();
    let report = run_job(
        "stubborn",
        "    runs-on: test\n    steps: [{ run: \"trap '' TERM; sleep 60\" }]\n",
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Failure);
}

#[tokio::test]
async fn reads_what_is_written_after_a_step_ended() {
    let report = run(
        "late",
        "    runs-on: test\n    steps: [{ run: '(sleep 0.2; echo late) &' }]\n",
    )
    .await;

    assert_eq!(report.log_of(0), ["late"]);
}

#[tokio::test]
async fn fails_a_job_without_a_workspace() {
    let name = "no-workspace";
    let in_the_way =
        std::env::temp_dir().join(format!("runner-test-{name}-{}", std::process::id()));
    std::fs::write(&in_the_way, "a file").unwrap();

    let report = run(name, "    runs-on: test\n    steps: [{ run: x }]\n").await;
    std::fs::remove_file(in_the_way).unwrap();

    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Cannot create the workspace"))
    );
}

#[tokio::test]
async fn fails_a_job_it_cannot_run() {
    for (name, job, reason) in [
        (
            "container",
            "    runs-on: boxed\n    steps: [{ run: x }]\n",
            "asks for a container",
        ),
        (
            "label",
            "    runs-on: other\n    steps: [{ run: x }]\n",
            "No label",
        ),
        (
            "condition",
            "    runs-on: test\n    steps: [{ run: x, if: false }]\n",
            "`if` of a step is not supported",
        ),
        (
            "empty-step",
            "    runs-on: test\n    steps: [{ name: nothing }]\n",
            "a step without `run`",
        ),
    ] {
        let report = run(name, job).await;
        assert_eq!(report.result(), TaskResult::Failure);
        assert!(
            report.lines.iter().any(|line| line.contains(reason)),
            "{name}: {:?}",
            report.lines
        );
    }
}
