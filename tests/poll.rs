// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::BTreeSet, env, fs, time::Duration};

use prost_types::{Struct, Value, value::Kind};

use forgejo_runner::{
    client::Client,
    config::{self, Config},
    job::Settings,
    poll::Poller,
    proto::runner::{
        FetchTaskRequest, FetchTaskResponse, Result as TaskResult, Task, UpdateLogRequest,
        UpdateLogResponse, UpdateTaskRequest, UpdateTaskResponse,
    },
};
use prost::Message;
use tokio::{sync::watch, time};
use uuid::Uuid;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

const FETCH: &str = "/api/actions/runner.v1.RunnerService/FetchTask";
const LOG: &str = "/api/actions/runner.v1.RunnerService/UpdateLog";
const UPDATE: &str = "/api/actions/runner.v1.RunnerService/UpdateTask";

fn poller(server: &MockServer) -> Poller {
    let config = Config::load(|name| {
        Some(match name {
            config::URL => server.uri(),
            config::UUID => "c9e50be9-a7c3-4aee-ba35-624c4ff8c519".to_owned(),
            config::TOKEN => "not-a-real-token".to_owned(),
            config::LABELS => "docker".to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    let settings = Settings {
        cache: None,
        server: config.url.clone(),
        labels: config.labels.clone(),
        work_dir: config.work_dir.clone(),
        timeout: config.timeout,
        job_env: config.job_env.clone(),
        valid_volumes: Default::default(),
        report_interval: Duration::from_secs(1),
        engine: config.engine.clone(),
        runner: config.uuid,
    };
    Poller::new(
        Client::new(&config).unwrap(),
        Duration::from_millis(1),
        settings,
    )
}

fn protobuf(message: &impl Message) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(message.encode_to_vec())
}

async fn offer_one_task(server: &MockServer) {
    let answer = FetchTaskResponse {
        task: Some(Task {
            id: 7,
            ..Task::default()
        }),
        ..FetchTaskResponse::default()
    };
    Mock::given(path(FETCH))
        .respond_with(protobuf(&answer))
        .mount(server)
        .await;
}

async fn received<T: Message + Default>(server: &MockServer, at: &str) -> Vec<T> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == at)
        .map(|request| T::decode(request.body.as_slice()).unwrap())
        .collect()
}

/// Takes one line at a time, to show that the rest is sent again.
fn take_one_line(request: &Request) -> ResponseTemplate {
    let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
    protobuf(&UpdateLogResponse {
        ack_index: sent.index + i64::from(!sent.rows.is_empty()),
    })
}

#[tokio::test]
async fn sends_the_whole_log_and_then_the_result() {
    let server = MockServer::start().await;
    offer_one_task(&server).await;
    Mock::given(path(LOG))
        .respond_with(take_one_line)
        .mount(&server)
        .await;
    // The first report of the result fails and is repeated.
    Mock::given(path(UPDATE))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(UPDATE))
        .respond_with(protobuf(&UpdateTaskResponse::default()))
        .mount(&server)
        .await;

    assert!(poller(&server).poll_once().await.unwrap());

    let logs: Vec<UpdateLogRequest> = received(&server, LOG).await;
    assert_eq!(
        logs.iter().map(|log| log.index).collect::<Vec<_>>(),
        [0, 1],
        "the retry of the result must not send to the closed log"
    );
    assert!(logs.iter().all(|log| log.task_id == 7 && log.no_more));
    let updates: Vec<UpdateTaskRequest> = received(&server, UPDATE).await;
    assert_eq!(updates.len(), 2);
    let state = updates[1].state.as_ref().unwrap();
    assert_eq!(state.result(), TaskResult::Failure);
    assert!(state.stopped_at.is_some());
}

#[tokio::test]
async fn repeats_the_request_key_until_a_fetch_succeeds() {
    let server = MockServer::start().await;
    Mock::given(path(FETCH))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse::default()))
        .mount(&server)
        .await;

    let mut poller = poller(&server);
    assert!(poller.poll_once().await.is_err());
    assert!(!poller.poll_once().await.unwrap());
    assert!(!poller.poll_once().await.unwrap());

    let keys: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| request.headers["x-runner-request-key"].clone())
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
}

/// Accepts every line and every state.
async fn accept_reports(server: &MockServer) {
    Mock::given(path(LOG))
        .respond_with(|request: &Request| {
            let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
            protobuf(&UpdateLogResponse {
                ack_index: sent.index + i64::try_from(sent.rows.len()).unwrap(),
            })
        })
        .mount(server)
        .await;
    Mock::given(path(UPDATE))
        .respond_with(protobuf(&UpdateTaskResponse::default()))
        .mount(server)
        .await;
}

#[tokio::test]
async fn names_the_job_and_the_repository() {
    let server = MockServer::start().await;
    let text = |value: &str| Value {
        kind: Some(Kind::StringValue(value.to_owned())),
    };
    let context = Struct {
        fields: [
            ("job".to_owned(), text("hello")),
            ("repository".to_owned(), text("owner/repo")),
        ]
        .into(),
    };
    let answer = FetchTaskResponse {
        task: Some(Task {
            id: 7,
            context: Some(context),
            ..Task::default()
        }),
        ..FetchTaskResponse::default()
    };
    Mock::given(path(FETCH))
        .respond_with(protobuf(&answer))
        .mount(&server)
        .await;
    accept_reports(&server).await;

    assert!(poller(&server).poll_once().await.unwrap());

    let logs: Vec<UpdateLogRequest> = received(&server, LOG).await;
    let first = &logs[0].rows[0].content;
    assert!(
        first.ends_with(r#"received job "hello" of owner/repo"#),
        "{first}"
    );
}

#[tokio::test]
async fn gives_up_on_a_server_that_takes_no_lines() {
    let server = MockServer::start().await;
    offer_one_task(&server).await;
    Mock::given(path(LOG))
        .respond_with(protobuf(&UpdateLogResponse { ack_index: 0 }))
        .expect(10)
        .mount(&server)
        .await;

    assert!(poller(&server).poll_once().await.unwrap());
    let updates: Vec<UpdateTaskRequest> = received(&server, UPDATE).await;
    assert!(updates.is_empty(), "the result must not overtake the log");
}

#[tokio::test]
async fn does_not_retry_an_impossible_acknowledgement() {
    let server = MockServer::start().await;
    offer_one_task(&server).await;
    Mock::given(path(LOG))
        .respond_with(protobuf(&UpdateLogResponse { ack_index: 99 }))
        .expect(1)
        .mount(&server)
        .await;

    assert!(poller(&server).poll_once().await.unwrap());
}

#[tokio::test]
async fn polls_until_told_to_stop() {
    let server = MockServer::start().await;
    // A failed fetch, then one task, then nothing.
    Mock::given(path(FETCH))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse {
            task: Some(Task {
                id: 7,
                ..Task::default()
            }),
            ..FetchTaskResponse::default()
        }))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse::default()))
        .mount(&server)
        .await;
    accept_reports(&server).await;

    let (shutdown, requested) = watch::channel(false);
    let running = tokio::spawn(poller(&server).run(requested));
    let idle_again = async {
        while received::<UpdateTaskRequest>(&server, UPDATE)
            .await
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), idle_again)
        .await
        .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
}

fn host_poller(server: &MockServer, capacity: &str) -> Poller {
    let config = Config::load(|name| {
        Some(match name {
            config::URL => server.uri(),
            config::UUID => "c9e50be9-a7c3-4aee-ba35-624c4ff8c519".to_owned(),
            config::TOKEN => "not-a-real-token".to_owned(),
            config::LABELS => "test:host".to_owned(),
            config::CAPACITY => capacity.to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    let settings = Settings {
        cache: None,
        server: config.url.clone(),
        labels: config.labels.clone(),
        work_dir: env::temp_dir().join(format!("runner-poll-{}", Uuid::new_v4())),
        timeout: Duration::from_secs(30),
        job_env: config.job_env.clone(),
        valid_volumes: Default::default(),
        report_interval: Duration::from_millis(50),
        engine: config.engine.clone(),
        runner: Uuid::new_v4(),
    };
    Poller::new(
        Client::new(&config).unwrap(),
        Duration::from_millis(10),
        settings,
    )
    .with_capacity(config.capacity)
}

/// A task that runs `script` on the host.
fn task(id: i64, script: &str) -> Task {
    let job = format!(
        "on: push\njobs:\n  test:\n    runs-on: test\n    steps: [{{ run: '{script}' }}]\n"
    );
    Task {
        id,
        workflow_payload: Some(job.into()),
        ..Task::default()
    }
}

/// Offers each of `tasks` once, in turn, and takes all that is reported.
async fn offer(server: &MockServer, tasks: Vec<Task>) {
    for task in tasks {
        let answer = FetchTaskResponse {
            task: Some(task),
            ..FetchTaskResponse::default()
        };
        Mock::given(path(FETCH))
            .respond_with(protobuf(&answer))
            .up_to_n_times(1)
            .mount(server)
            .await;
    }
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse::default()))
        .mount(server)
        .await;
    Mock::given(path(LOG))
        .respond_with(|request: &Request| {
            let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
            protobuf(&UpdateLogResponse {
                ack_index: sent.index + i64::try_from(sent.rows.len()).unwrap(),
            })
        })
        .mount(server)
        .await;
    Mock::given(path(UPDATE))
        .respond_with(protobuf(&UpdateTaskResponse::default()))
        .mount(server)
        .await;
}

async fn succeeded(server: &MockServer) -> BTreeSet<i64> {
    let updates: Vec<UpdateTaskRequest> = received(server, UPDATE).await;
    updates
        .into_iter()
        .filter_map(|update| update.state)
        .filter(|state| state.result() == TaskResult::Success)
        .map(|state| state.id)
        .collect()
}

async fn wait_until(mut reached: impl AsyncFnMut() -> bool) {
    time::timeout(Duration::from_secs(20), async {
        while !reached().await {
            time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_as_many_tasks_at_once_as_it_has_slots() {
    let server = MockServer::start().await;
    let dir = env::temp_dir().join(format!("runner-meet-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    // Each waits for the other, so neither ends unless both run.
    let meet = |own: &str, other: &str| {
        let dir = dir.display();
        format!("touch {dir}/{own}; until [ -e {dir}/{other} ]; do sleep 0.1; done")
    };
    offer(
        &server,
        vec![task(1, &meet("a", "b")), task(2, &meet("b", "a"))],
    )
    .await;
    let (shutdown, requested) = watch::channel(false);
    let poller = host_poller(&server, "2").with_shutdown_timeout(Duration::from_secs(20));
    let running = tokio::spawn(poller.run(requested));
    wait_until(async || received::<FetchTaskRequest>(&server, FETCH).await.len() >= 2).await;

    // The tasks that run are finished all the same, as there is time for it.
    shutdown.send(true).unwrap();
    time::timeout(Duration::from_secs(20), running)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(succeeded(&server).await, BTreeSet::from([1, 2]));
    let fetches: Vec<FetchTaskRequest> = received(&server, FETCH).await;
    let asked: Vec<_> = fetches.iter().map(|fetch| fetch.task_capacity).collect();
    assert_eq!(asked[..2], [Some(2), Some(1)]);
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn takes_the_next_task_when_a_slot_is_free_again() {
    let server = MockServer::start().await;
    offer(&server, vec![task(1, "true"), task(2, "true")]).await;
    let (shutdown, requested) = watch::channel(false);
    let running = tokio::spawn(host_poller(&server, "1").run(requested));

    wait_until(async || succeeded(&server).await.len() == 2).await;
    drop(shutdown);
    time::timeout(Duration::from_secs(20), running)
        .await
        .unwrap()
        .unwrap();
}

async fn logged(server: &MockServer) -> Vec<String> {
    let logs: Vec<UpdateLogRequest> = received(server, LOG).await;
    logs.into_iter()
        .flat_map(|log| log.rows)
        .map(|row| row.content)
        .collect()
}

/// By default nothing waits for a job that runs, but it cleans up and Forgejo learns its end.
#[tokio::test]
async fn cancels_the_tasks_that_still_run_when_the_time_to_stop_is_up() {
    let server = MockServer::start().await;
    let job = "on: push
jobs:
  test:
    runs-on: test
    steps:
      - run: echo started; sleep 60
      - run: echo cleaned
        if: always()
";
    let task = Task {
        id: 1,
        workflow_payload: Some(job.into()),
        ..Task::default()
    };
    offer(&server, vec![task]).await;
    let (shutdown, requested) = watch::channel(false);
    let running = tokio::spawn(host_poller(&server, "1").run(requested));
    wait_until(async || logged(&server).await.iter().any(|line| line == "started")).await;

    shutdown.send(true).unwrap();
    time::timeout(Duration::from_secs(20), running)
        .await
        .unwrap()
        .unwrap();

    let lines = logged(&server).await;
    let why = "The runner is stopping, so the job is cancelled.";
    assert_eq!(lines.iter().filter(|line| *line == why).count(), 1);
    assert!(lines.iter().any(|line| line == "cleaned"), "{lines:?}");
    let updates: Vec<UpdateTaskRequest> = received(&server, UPDATE).await;
    let last = updates.last().and_then(|update| update.state.as_ref());
    assert_eq!(
        last.map(|state| state.result()),
        Some(TaskResult::Cancelled)
    );
}

/// A job does not go on only because the server cannot be told about it just now.
#[tokio::test]
async fn cancels_a_task_to_stop_also_while_the_server_is_away() {
    let server = MockServer::start().await;
    Mock::given(path(UPDATE))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(20)
        .mount(&server)
        .await;
    offer(&server, vec![task(1, "sleep 60")]).await;
    let (shutdown, requested) = watch::channel(false);
    let running = tokio::spawn(host_poller(&server, "1").run(requested));
    wait_until(async || {
        !received::<UpdateTaskRequest>(&server, UPDATE)
            .await
            .is_empty()
    })
    .await;

    shutdown.send(true).unwrap();

    time::timeout(Duration::from_secs(40), running)
        .await
        .unwrap()
        .unwrap();
}
