// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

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
fn tells_its_version_and_ends() {
    let output = Command::new(BINARY).arg("--version").output().unwrap();

    assert!(output.status.success());
    let told = String::from_utf8(output.stdout).unwrap();
    let start = format!("forgejo-runner {} (", env!("CARGO_PKG_VERSION"));
    assert!(told.starts_with(&start), "{told}");
}

#[test]
fn refuses_an_argument_it_does_not_know() {
    let output = Command::new(BINARY).arg("daemon").output().unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown argument \"daemon\""));
}

#[test]
fn says_what_is_missing() {
    let output = Command::new(BINARY)
        .env_remove(config::URL)
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let log = String::from_utf8_lossy(&output.stderr);
    // The version comes first, even where the runner cannot start.
    assert!(
        log.lines()
            .next()
            .is_some_and(|line| line.contains("forgejo-runner-rs starts")),
        "{log}"
    );
    assert!(log.contains("FORGEJO_INSTANCE_URL is not set"));
}

/// As the first process the binary runs itself once more, see `init`. It takes a namespace of its
/// own to be the first, so this does nothing where one cannot be had.
#[cfg(target_os = "linux")]
#[test]
fn reports_the_end_of_the_runner_as_the_first_process() {
    let unshare = || {
        let mut command = Command::new("unshare");
        command.args(["--user", "--map-root-user", "--pid", "--fork"]);
        command
    };
    if !unshare().arg("true").status().is_ok_and(|s| s.success()) {
        return;
    }

    let output = unshare()
        .arg(BINARY)
        .env_remove(config::URL)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("FORGEJO_INSTANCE_URL is not set"));
}

/// Runs the binary with `labels` until it asks for a task, ends it, and returns what it logged.
async fn polls_and_stops_on_sigterm(labels: &str) -> String {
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

    let runner = Command::new(BINARY)
        .env(config::URL, server.uri())
        .env(config::UUID, "c9e50be9-a7c3-4aee-ba35-624c4ff8c519")
        .env(config::TOKEN, "not-a-real-token")
        .env(config::LABELS, labels)
        // A missing engine is worth a warning, and no reason to stop. So is one without TLS.
        .env(config::ENGINE, "tcp://127.0.0.1:1")
        .env_remove(config::TOKEN_FILE)
        .env_remove(config::FETCH_INTERVAL)
        .stderr(Stdio::piped())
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
    let output = runner.wait_with_output().unwrap();
    let status = output.status;
    let logged = String::from_utf8_lossy(&output.stderr);

    started.unwrap();
    assert!(signalled.success());
    assert!(status.success(), "{status}");
    logged.into_owned()
}

#[tokio::test]
async fn declares_polls_and_stops_on_sigterm() {
    let logged = polls_and_stops_on_sigterm("docker").await;

    for warning in [
        "the container engine is not there",
        "the container engine is reached without TLS",
    ] {
        assert!(logged.contains(warning), "{logged}");
    }
}

#[tokio::test]
async fn does_not_ask_for_an_engine_for_jobs_on_the_host() {
    let logged = polls_and_stops_on_sigterm("host:host").await;

    assert!(
        !logged.contains("the container engine is not there"),
        "{logged}"
    );
}
