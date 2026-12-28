// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

use forgejo_runner::{
    client::{Client, ClientError},
    config::{self, Config},
    proto::{
        ping::PingResponse,
        runner::{DeclareRequest, DeclareResponse, Runner},
    },
};
use prost::Message;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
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
