// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use forgejo_runner::{
    client::{Client, ClientError},
    config::{self, Config},
    proto::{
        ping::PingResponse,
        runner::{DeclareRequest, DeclareResponse, Runner, UpdateLogRequest, UpdateLogResponse},
    },
    report::{Outcome, Reporter},
};
use prost::Message;
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{body_bytes, header, method, path},
};

const UUID: &str = "c9e50be9-a7c3-4aee-ba35-624c4ff8c519";
const DECLARE: &str = "/api/actions/runner.v1.RunnerService/Declare";

fn client(server: &MockServer) -> Client {
    let config = Config::load(|name| {
        Some(match name {
            config::URL => server.uri(),
            config::UUID => UUID.to_owned(),
            config::TOKEN => "not-a-real-token".to_owned(),
            config::LABELS => "docker".to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    Client::new(&config).unwrap()
}

fn request() -> DeclareRequest {
    DeclareRequest {
        version: "1".to_owned(),
        labels: vec!["docker".to_owned()],
    }
}

#[tokio::test]
async fn declares_with_the_credentials() {
    let server = MockServer::start().await;
    let answer = DeclareResponse {
        runner: Some(Runner {
            name: "test".to_owned(),
            ..Runner::default()
        }),
    };
    Mock::given(method("POST"))
        .and(path(DECLARE))
        .and(header("x-runner-uuid", UUID))
        .and(header("x-runner-token", "not-a-real-token"))
        .and(header("content-type", "application/proto"))
        .and(body_bytes(request().encode_to_vec()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(answer.encode_to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(client(&server).declare(&request()).await.unwrap(), answer);
}

#[tokio::test]
async fn reports_the_message_of_the_server() {
    let server = MockServer::start().await;
    Mock::given(path(DECLARE))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "code": "unauthenticated",
            "message": "unregistered runner",
        })))
        .mount(&server)
        .await;

    let error = client(&server).declare(&request()).await.unwrap_err();
    assert!(matches!(
        error,
        ClientError::Server { message, .. } if message == "unregistered runner"
    ));
}

#[tokio::test]
async fn does_not_follow_redirects() {
    let server = MockServer::start().await;
    let elsewhere = MockServer::start().await;
    Mock::given(path(DECLARE))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", elsewhere.uri().as_str()),
        )
        .mount(&server)
        .await;

    assert!(client(&server).declare(&request()).await.is_err());
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn pings() {
    let server = MockServer::start().await;
    let answer = PingResponse {
        data: "hello".to_owned(),
    };
    Mock::given(path("/api/actions/ping.v1.PingService/Ping"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(answer.encode_to_vec()))
        .mount(&server)
        .await;

    assert_eq!(client(&server).ping("hello").await.unwrap(), answer);
}

#[tokio::test]
async fn knows_which_errors_can_pass() {
    let server = MockServer::start().await;
    for (status, transient) in [(503, true), (429, true), (401, false)] {
        server.reset().await;
        Mock::given(path(DECLARE))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let error = client(&server).declare(&request()).await.unwrap_err();
        assert_eq!(error.is_transient(), transient, "status {status}");
    }

    server.reset().await;
    Mock::given(path(DECLARE))
        .respond_with(ResponseTemplate::new(200).set_body_string("not protobuf"))
        .mount(&server)
        .await;
    let error = client(&server).declare(&request()).await.unwrap_err();
    assert!(!error.is_transient());
}

/// What a server answers to summaries, and what the log then says.
async fn summarized(status: u16) -> Vec<String> {
    let server = MockServer::start().await;
    let done = ResponseTemplate::new(200);
    for (at, answer) in [
        ("UpdateStepSummary", ResponseTemplate::new(status)),
        ("UpdateTask", done),
    ] {
        Mock::given(path(format!("/api/actions/runner.v1.RunnerService/{at}")))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/actions/runner.v1.RunnerService/UpdateLog"))
        .respond_with(|request: &Request| {
            let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
            let ack_index = sent.index + i64::try_from(sent.rows.len()).unwrap();
            let answer = UpdateLogResponse { ack_index };
            ResponseTemplate::new(200).set_body_bytes(answer.encode_to_vec())
        })
        .mount(&server)
        .await;
    let client = client(&server);
    let mut reporter = Reporter::new(&client, 1, Duration::from_millis(1));
    reporter.summarize(0, &"x".repeat(1024 * 1024 + 1));
    reporter.sync().await.unwrap();
    reporter.finish(Outcome::Success).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|request| request.url.path().ends_with("UpdateLog"))
        .flat_map(|request| {
            let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
            sent.rows.into_iter().map(|row| row.content)
        })
        .collect()
}

#[tokio::test]
async fn keeps_a_task_going_without_its_summaries() {
    let cut = "The summary of the step is cut off at 1 MiB.";
    let older = "This Forgejo instance does not show summaries of steps.";

    assert_eq!(summarized(501).await, [cut, older]);
    assert_eq!(summarized(404).await, [cut, older]);
    assert_eq!(summarized(500).await, [cut]);
}
