//! Runs the binary as a deployment does.

use std::{
    process::{Command, Stdio},
    time::Duration,
};

use forgejo_runner::{
    config,
    proto::runner::{DeclareResponse, FetchTaskResponse},
};
use prost::Message;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const BINARY: &str = env!("CARGO_BIN_EXE_forgejo-runner");
const FETCH: &str = "/api/actions/runner.v1.RunnerService/FetchTask";

#[test]
fn says_what_is_missing() {
    let output = Command::new(BINARY)
        .env_remove(config::URL)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("FORGEJO_INSTANCE_URL is not set"));
}

#[tokio::test]
async fn declares_polls_and_stops_on_sigterm() {
    let server = MockServer::start().await;
    for (at, body) in [
        (
            "/api/actions/runner.v1.RunnerService/Declare",
            DeclareResponse::default().encode_to_vec(),
        ),
        (FETCH, FetchTaskResponse::default().encode_to_vec()),
    ] {
        Mock::given(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
    }

    let mut runner = Command::new(BINARY)
        .env(config::URL, server.uri())
        .env(config::UUID, "c9e50be9-a7c3-4aee-ba35-624c4ff8c519")
        .env(config::TOKEN, "not-a-real-token")
        .env(config::LABELS, "docker")
        .env_remove(config::TOKEN_FILE)
        .env_remove(config::FETCH_INTERVAL)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let polling = async {
        loop {
            let requests = server.received_requests().await.unwrap();
            if requests.iter().any(|request| request.url.path() == FETCH) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let started = tokio::time::timeout(Duration::from_secs(20), polling).await;
    let signalled = Command::new("kill")
        .args(["-TERM", &runner.id().to_string()])
        .status()
        .unwrap();
    let status = runner.wait().unwrap();

    started.unwrap();
    assert!(signalled.success());
    assert!(status.success(), "{status}");
}
