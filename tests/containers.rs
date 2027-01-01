// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs jobs in containers of a real engine: set `FORGEJO_RUNNER_TEST_ENGINE` to its socket, or
//! these tests do nothing.

mod common;

use std::{
    collections::BTreeMap,
    env, process,
    time::{Duration, Instant},
};

use common::{Report, run_task};
use forgejo_runner::{
    engine::{Address, Engine, Share, Spec},
    proto::runner::{Result as TaskResult, Task},
};
use prost_types::{Struct, Value, value::Kind};
use tokio::sync::OnceCell;

/// An image without `bash`.
const IMAGE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

static WARM_UP: OnceCell<()> = OnceCell::const_new();

/// On a new machine, pulling the image and creating the first containers from it can take many
/// seconds, which would count against the time of the jobs. So one container is made before.
async fn warm_up(socket: &str) {
    let engine = Engine::new(socket.parse::<Address>().unwrap());
    if engine.image(IMAGE).await.unwrap().is_none() {
        engine.pull(IMAGE, None, None, None).await.unwrap();
    }
    let name = format!("warm-up-{}", process::id());
    let spec = Spec {
        image: IMAGE,
        entrypoint: None,
        arguments: &[],
        env: &BTreeMap::new(),
        directory: None,
        share: Share::Volume("/shared"),
        network: None,
        ports: &[],
        health: None,
        extras: None,
    };
    engine.create(&name, &spec, None).await.unwrap();
    engine.remove(&name).await.unwrap();
}

/// Each test needs its own id, which names the container.
async fn run(id: i64, job: &str, timeout: Duration, server: TaskResult) -> Option<Report> {
    run_from(IMAGE, id, job, timeout, server).await
}

async fn run_from(
    image: &str,
    id: i64,
    job: &str,
    timeout: Duration,
    server: TaskResult,
) -> Option<Report> {
    let socket = env::var("FORGEJO_RUNNER_TEST_ENGINE").ok()?;
    let task = Task {
        id,
        ..Task::default()
    };
    WARM_UP.get_or_init(|| warm_up(&socket)).await;
    let name = format!("container-{id}");
    Some(run_task(&name, job, timeout, server, task, (image, &socket)).await)
}

#[tokio::test]
async fn runs_the_steps_in_a_container() {
    let job = r#"    runs-on: boxed
    env: { GREETING: hello }
    steps:
      - id: first
        run: |
          echo "$GREETING" > file
          cat /etc/os-release | head -1
          echo "where=$PWD" >> "$GITHUB_OUTPUT"
          echo "MORE=from-env-file" >> "$GITHUB_ENV"
          mkdir bin && printf '#!/bin/sh\necho from-the-tool\n' > bin/tool && chmod +x bin/tool
          echo "$PWD/bin" >> "$GITHUB_PATH"
          sleep 60 & echo $! > pid
      - run: |
          cat file
          echo "${{ steps.first.outputs.where }} $MORE"
          tool
          kill -0 "$(cat pid)" && echo still-running
          test -f "$GITHUB_EVENT_PATH" && echo has-event
          echo "${CARGO_MANIFEST_DIR:-clean}"
        working-directory: .
      - run: echo to-stderr >&2; exit 2
"#;
    let limit = Duration::from_secs(60);
    let Some(report) = run(9001, job, limit, TaskResult::Unspecified).await else {
        return;
    };

    use TaskResult::{Failure, Success};
    assert_eq!(
        report.steps(),
        [Success, Success, Failure],
        "{:?}",
        report.lines
    );
    assert_eq!(report.log_of(0), [r#"NAME="Alpine Linux""#]);
    assert_eq!(
        report.log_of(1),
        [
            "hello",
            "/tmp/forgejo-runner/9001/workspace from-env-file",
            "from-the-tool",
            "still-running",
            "has-event",
            "clean",
        ]
    );
    assert_eq!(report.log_of(2), ["to-stderr"]);
}

#[tokio::test]
async fn stops_and_still_cleans_up_in_a_container() {
    let job = r#"    runs-on: boxed
    steps:
      - run: echo kept > file; sleep 60
      - run: cat file
        if: always()
"#;
    let started = Instant::now();
    let limit = Duration::from_secs(5);
    let Some(report) = run(9002, job, limit, TaskResult::Unspecified).await else {
        return;
    };

    assert!(started.elapsed() < Duration::from_secs(40));
    use TaskResult::{Failure, Success};
    assert_eq!(report.steps(), [Failure, Success], "{:?}", report.lines);
    assert_eq!(report.log_of(1), ["kept"]);
}

#[tokio::test]
async fn can_be_cancelled_in_a_container() {
    let job = "    runs-on: boxed\n    steps: [{ run: sleep 60 }, { run: echo not-reached }]\n";
    let started = Instant::now();
    let limit = Duration::from_secs(120);
    let Some(report) = run(9003, job, limit, TaskResult::Cancelled).await else {
        return;
    };

    assert!(started.elapsed() < Duration::from_secs(40));
    assert_eq!(report.result(), TaskResult::Cancelled);
}

#[tokio::test]
async fn fails_a_step_whose_shell_the_image_lacks() {
    let job = "    runs-on: boxed\n    steps: [{ run: 'true', shell: bash }]\n";
    let limit = Duration::from_secs(60);
    let Some(report) = run(9004, job, limit, TaskResult::Unspecified).await else {
        return;
    };

    assert_eq!(report.result(), TaskResult::Failure);
}

/// Uses an image that no other test does, so that on a new machine the job has to pull it.
#[tokio::test]
async fn pulls_the_image_of_a_job() {
    let image = "busybox@sha256:5b0da975d434fb4475a57a353c505122dffbe8b066b7414a3a4391e20bc41028";
    let job = "    runs-on: boxed\n    steps: [{ run: echo here }]\n";
    let limit = Duration::from_secs(120);
    let Some(report) = run_from(image, 9005, job, limit, TaskResult::Unspecified).await else {
        return;
    };

    assert_eq!(report.log_of(0), ["here"], "{:?}", report.lines);
}

#[tokio::test]
async fn fails_the_steps_after_the_container_stopped() {
    // The first process of the container ends on this signal.
    let job = r#"    runs-on: boxed
    steps:
      - run: kill 1; sleep 30
      - run: echo not-reached
        if: always()
"#;
    let limit = Duration::from_secs(120);
    let Some(report) = run(9006, job, limit, TaskResult::Unspecified).await else {
        return;
    };

    use TaskResult::Failure;
    assert_eq!(report.steps(), [Failure, Failure], "{:?}", report.lines);
}

#[tokio::test]
async fn reaches_the_cache_from_a_container() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let repository = Value {
        kind: Some(Kind::StringValue("o/r".to_owned())),
    };
    let task = Task {
        id: 9020,
        context: Some(Struct {
            fields: [("repository".to_owned(), repository)].into(),
        }),
        ..Task::default()
    };
    WARM_UP.get_or_init(|| warm_up(&socket)).await;
    let job = r#"    runs-on: boxed
    steps:
      - run: wget -S -q -O /dev/null "${ACTIONS_CACHE_URL}_apis/artifactcache/cache?keys=a&version=v" 2>&1
"#;

    let report = run_task(
        "container-cache",
        job,
        Duration::from_secs(60),
        TaskResult::Unspecified,
        task,
        (IMAGE, &socket),
    )
    .await;

    assert!(
        report.log_of(0).iter().any(|line| line.contains("204")),
        "{:?}",
        report.lines
    );
}

#[tokio::test]
async fn gives_containers_what_the_workflow_asks_for() {
    // A name of its own would leave one more volume behind with every run.
    let volume = "runner-test-kept";
    let job = format!(
        r#"    runs-on: boxed
    container:
      image: {IMAGE}
      volumes: ['{volume}:/kept', /new, '/etc:/host-etc']
      options: --tmpfs /memory --hostname box --memory 256m --cpus 1 --user 1000 --privileged
      ports: [80]
    services:
      one:
        image: {IMAGE}
        cmd: [sleep, '60']
        volumes: ['{volume}:/kept']
        options: --health-cmd 'grep -q from-the-job /kept/file' --health-interval 1s --health-retries 30
    steps:
      - run: |
          hostname; id -u
          grep -c ' /memory tmpfs ' /proc/mounts
          test -d /new && test ! -e /host-etc && echo mounted-as-allowed
"#
    );
    // The service is ready once it sees the file, which the job before writes to the volume.
    let fill = format!(
        r#"    runs-on: boxed
    container:
      image: {IMAGE}
      volumes: ['{volume}:/kept']
    steps:
      - run: echo from-the-job > /kept/file
"#
    );
    let limit = Duration::from_secs(60);
    let Some(filled) = run(9050, &fill, limit, TaskResult::Unspecified).await else {
        return;
    };
    assert_eq!(filled.steps(), [TaskResult::Success], "{:?}", filled.lines);

    let report = run(9051, &job, limit, TaskResult::Unspecified)
        .await
        .unwrap();

    assert_eq!(report.steps(), [TaskResult::Success], "{:?}", report.lines);
    assert_eq!(report.log_of(0), ["box", "1000", "1", "mounted-as-allowed"]);
    for note in [
        "The option --privileged is not supported, and is ignored.",
        "The volume \"/etc:/host-etc\" is not allowed, and is ignored.",
    ] {
        assert!(report.lines.iter().any(|line| line == note), "{note}");
    }
}
