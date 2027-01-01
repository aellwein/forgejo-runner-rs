// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs one job against a server that records what is reported.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use forgejo_runner::{
    cache::{Cache, RunsOn},
    client::Client,
    config::{self, Config},
    job::Settings,
    poll::Poller,
    proto::runner::{
        FetchTaskResponse, Result as TaskResult, Task, TaskState, UpdateLogRequest,
        UpdateLogResponse, UpdateStepSummaryRequest, UpdateStepSummaryResponse, UpdateTaskRequest,
        UpdateTaskResponse,
    },
};
use prost::Message;
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

const FETCH: &str = "/api/actions/runner.v1.RunnerService/FetchTask";
const LOG: &str = "/api/actions/runner.v1.RunnerService/UpdateLog";
const SUMMARY: &str = "/api/actions/runner.v1.RunnerService/UpdateStepSummary";
const UPDATE: &str = "/api/actions/runner.v1.RunnerService/UpdateTask";

// Each test binary compiles this module and uses its own part of it, so the lint is wrong here.
#[allow(dead_code)]
pub struct Report {
    pub lines: Vec<String>,
    pub state: TaskState,
    pub work_dir: PathBuf,
    pub outputs: BTreeMap<String, String>,
    /// The summary of each step that has one, as last sent.
    pub summaries: BTreeMap<i64, String>,
}

impl Report {
    pub fn result(&self) -> TaskResult {
        self.state.result()
    }

    pub fn steps(&self) -> Vec<TaskResult> {
        self.state.steps.iter().map(|step| step.result()).collect()
    }

    /// The lines that the step `index` wrote.
    pub fn log_of(&self, index: usize) -> &[String] {
        let step = &self.state.steps[index];
        let start = usize::try_from(step.log_index).unwrap();
        &self.lines[start..start + usize::try_from(step.log_length).unwrap()]
    }
}

fn protobuf(message: &impl Message) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(message.encode_to_vec())
}

/// Like `run_job`, for a task that carries `task` besides its workflow. `boxed` is a label whose
/// jobs run in a container of the engine at `socket`.
pub async fn run_task(
    name: &str,
    job: &str,
    timeout: Duration,
    server_result: TaskResult,
    task: Task,
    (boxed, socket): (&str, &str),
) -> Report {
    let server = MockServer::start().await;
    let payload = format!("on: push\njobs:\n  test:\n{job}");
    let task = Task {
        id: if task.id == 0 { 7 } else { task.id },
        workflow_payload: Some(payload.into()),
        ..task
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
    Mock::given(path(SUMMARY))
        .respond_with(protobuf(&UpdateStepSummaryResponse {}))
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
            // Tests that run at the same time must not share the cache.
            config::CACHE_DIR => work_dir.join("cache").display().to_string(),
            config::LABELS => format!("test:host,boxed:docker://{boxed}"),
            config::ENGINE => socket.to_owned(),
            config::VALID_VOLUMES => "runner-test-*".to_owned(),
            _ => return None,
        })
    })
    .unwrap()
    // What every job of these tests gets from the runner.
    .with_job_env(
        [("EVERY_JOB", "configured"), ("CI", "configured")]
            .map(|(name, value)| (format!("{}{name}", config::JOB_ENV), value.to_owned())),
    )
    .unwrap();
    // Without an engine nothing runs in a container, so nothing needs the network.
    let runs_on = if socket.starts_with("tcp://") || Path::new(socket).exists() {
        RunsOn::Container
    } else {
        RunsOn::Host
    };
    let cache = Cache::optional(config.cache.as_ref(), runs_on).await;
    let settings = Settings {
        cache,
        server: config.url.clone(),
        labels: config.labels.clone(),
        work_dir: work_dir.clone(),
        timeout,
        job_env: config.job_env.clone(),
        valid_volumes: config.valid_volumes.clone(),
        report_interval: Duration::from_millis(50),
        engine: config.engine.clone(),
        // Tests that run at the same time, or again, must not meet.
        runner: Uuid::new_v4(),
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
    let outputs = requests
        .iter()
        .rfind(|request| request.url.path() == UPDATE)
        .map(|request| UpdateTaskRequest::decode(request.body.as_slice()).unwrap())
        .unwrap()
        .outputs;
    let summaries = requests
        .iter()
        .filter(|request| request.url.path() == SUMMARY)
        .map(|request| UpdateStepSummaryRequest::decode(request.body.as_slice()).unwrap())
        .flat_map(|request| request.summaries)
        .map(|summary| (summary.step_number, summary.content))
        .collect();
    Report {
        summaries,
        lines,
        state,
        work_dir,
        outputs: outputs.into_iter().collect(),
    }
}
