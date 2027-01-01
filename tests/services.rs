// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs jobs with service containers. Those that need a container engine do nothing unless
//! `FORGEJO_RUNNER_TEST_ENGINE` names one that publishes ports on this machine.

mod common;

use std::{env, time::Duration};

use common::{Report, run_task};
use forgejo_runner::{
    engine::Engine,
    proto::runner::{Result as TaskResult, Task},
};

const IMAGE: &str =
    "node:26-alpine@sha256:5f34ae846dc28d3666d2929d94301a3cf79ca946c36f467525ee869dfb171e33";
const NO_ENGINE: &str = "/nonexistent/engine.sock";

/// A service that answers on port 8080 with its `GREETING`, and is ready after a moment.
const WEB: &str = r#"
      web:
        image: IMAGE
        env: { GREETING: "hello from ${{ 'test' }}" }
        ports: [8080]
        cmd:
          - node
          - -e
          - >-
            setTimeout(() => require('http').createServer((q, s) => s.end(process.env.GREETING))
            .listen(8080, () => require('fs').writeFileSync('/tmp/ready', '')), 1500)
        options: --health-cmd "test -f /tmp/ready" --health-interval 1s --health-retries 30
      none:
        image: ''
      unchecked:
        image: IMAGE
        cmd: [sleep, '60']
"#;

async fn run(name: &str, job: &str, timeout: Duration, socket: &str) -> Report {
    let job = job.replace("IMAGE", IMAGE);
    let task = Task::default();
    let ignored = TaskResult::Unspecified;
    run_task(name, &job, timeout, ignored, task, (IMAGE, socket)).await
}

/// The engine of the tests, with the image, which a new machine would else pull in a test whose
/// time is short.
async fn engine() -> Option<String> {
    let socket = env::var("FORGEJO_RUNNER_TEST_ENGINE").ok()?;
    let engine = Engine::new(socket.parse().unwrap());
    if engine.image(IMAGE).await.unwrap().is_none() {
        engine.pull(IMAGE, None, None, None).await.unwrap();
    }
    Some(socket)
}

fn assert_logged(report: &Report, text: &str) {
    let found = report.lines.iter().any(|line| line.contains(text));
    assert!(found, "{text:?} is not in {:?}", report.lines);
}

#[tokio::test]
async fn reaches_a_service_by_its_name_from_a_container() {
    let Some(socket) = engine().await else {
        return;
    };
    let job = format!(
        r#"    runs-on: boxed
    services:{WEB}
    steps:
      - run: node -e "fetch('http://web:8080').then(r => r.text()).then(console.log)"
      - run: |
          echo "${{{{ job.services.web.network == job.container.network }}}} ${{{{ job.status }}}}"
"#
    );

    let report = run("service-boxed", &job, Duration::from_secs(60), &socket).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.steps(), [TaskResult::Success; 2]);
    assert_eq!(report.log_of(0), ["hello from test"]);
    assert_eq!(report.log_of(1), ["true success"]);
}

#[tokio::test]
async fn reaches_a_service_by_its_published_port_from_the_host() {
    let Some(socket) = engine().await else {
        return;
    };
    let job = format!(
        r#"    runs-on: test
    services:{WEB}
    steps:
      - run: |
          node -e "fetch('http://127.0.0.1:${{{{ job.services.web.ports['8080'] }}}}')
            .then(r => r.text()).then(console.log)"
"#
    );

    let report = run("service-host", &job, Duration::from_secs(60), &socket).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.log_of(0), ["hello from test"]);
}

#[tokio::test]
async fn says_why_a_service_is_not_ready() {
    let Some(socket) = engine().await else {
        return;
    };
    for (name, service, timeout, reasons) in [
        (
            "service-ended",
            "{ image: IMAGE, cmd: [sh, -c, 'echo broken; exit 3'], options: '--health-cmd false' }",
            60,
            ["broken", "ended with exit code 3"],
        ),
        (
            "service-unhealthy",
            "{ image: IMAGE, cmd: [sh, -c, 'echo waiting; sleep 60'], \
             options: '--health-cmd false --health-interval 1s --health-retries 1' }",
            60,
            ["waiting", "did not become healthy"],
        ),
        (
            "service-slow",
            "{ image: IMAGE, cmd: [sleep, '60'], options: '--health-cmd false' }",
            4,
            [
                "Starting the services",
                "Timed out while starting the services",
            ],
        ),
        (
            "service-missing",
            "{ image: 'localhost:1/none:1' }",
            60,
            ["Cannot start the service db", "localhost:1/none:1"],
        ),
    ] {
        let job = format!(
            "    runs-on: test\n    services:\n      db: {service}\n    steps: [{{ run: x }}]\n"
        );

        let report = run(name, &job, Duration::from_secs(timeout), &socket).await;

        assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
        for reason in reasons {
            assert_logged(&report, reason);
        }
    }
}

#[tokio::test]
async fn refuses_services_it_cannot_start() {
    for (name, service, reason) in [
        (
            "service-option",
            "{ image: a, options: --cpus many }",
            "the option \"--cpus\" needs another value",
        ),
        (
            "service-login",
            "{ image: a, credentials: { username: u } }",
            "`credentials` take a `username` and a `password`",
        ),
        (
            "service-login-empty",
            "{ image: a, credentials: { username: u, password: '' } }",
            "the password of the `credentials` is empty",
        ),
        (
            "service-login-expression",
            "{ image: a, credentials: { username: '${{ jobs.a }}', password: p } }",
            "cannot evaluate the username of the `credentials`",
        ),
        (
            "service-port",
            "{ image: a, ports: [x] }",
            "cannot publish the port \"x\"",
        ),
        (
            "service-expression",
            "{ image: '${{ jobs.a }}' }",
            "the context `jobs` is not available",
        ),
        (
            "service-variable",
            "{ image: a, env: { A: '${{ jobs.a }}' } }",
            "the context `jobs` is not available",
        ),
        (
            "service-engine",
            "{ image: a }",
            "cannot connect to the container engine",
        ),
    ] {
        let job = format!(
            "    runs-on: test\n    services:\n      db: {service}\n    steps: [{{ run: x }}]\n"
        );

        let report = run(name, &job, Duration::from_secs(30), NO_ENGINE).await;

        assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
        assert_logged(&report, reason);
    }
}
