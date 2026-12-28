// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use prost_types::{Struct, Value, value::Kind};

use forgejo_runner::{
    client::Client,
    config::{self, Config},
    job::Settings,
    poll::Poller,
    proto::runner::{
        FetchTaskResponse, Result as TaskResult, Task, UpdateLogRequest, UpdateLogResponse,
        UpdateTaskRequest, UpdateTaskResponse,
    },
};
use prost::Message;
use tokio::sync::watch;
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
