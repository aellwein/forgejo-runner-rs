// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Jobs that name a container of their own. Where one is started this needs an engine, so those
//! tests do nothing unless `FORGEJO_RUNNER_TEST_ENGINE` names one.

mod common;

use std::{env, time::Duration};

use common::{Report, run_task};
use forgejo_runner::proto::runner::{Result as TaskResult, Task};

const IMAGE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";
const NO_ENGINE: &str = "/nonexistent/engine.sock";

async fn run(name: &str, job: &str, socket: &str) -> Report {
    let task = Task::default();
    let limit = Duration::from_secs(60);
    let ignored = TaskResult::Unspecified;
    run_task(name, job, limit, ignored, task, ("unused:1", socket)).await
}

#[tokio::test]
async fn runs_the_steps_in_the_container_that_the_job_names() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    // On a label for the host, too.
    for (name, label) in [("own-boxed", "boxed"), ("own-host", "test")] {
        let job = format!(
            r#"    runs-on: {label}
    strategy: {{ matrix: {{ image: ['{IMAGE}'] }} }}
    container:
      image: ${{{{ matrix.image }}}}
      env:
        WHO: ${{{{ matrix.image && 'container' }}}}
        NUMBER: 7
        PATH: /opt/own:/usr/sbin:/usr/bin:/sbin:/bin
    steps:
      - run: . /etc/os-release; echo "$ID $WHO $NUMBER"; echo "$PATH"
      - run: echo "$WHO"
        env: {{ WHO: step }}
"#
        );

        let report = run(name, &job, &socket).await;

        assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
        assert_eq!(
            report.log_of(0),
            [
                "alpine container 7",
                "/opt/own:/usr/sbin:/usr/bin:/sbin:/bin"
            ]
        );
        assert_eq!(report.log_of(1), ["step"]);
        assert_eq!(report.steps(), [TaskResult::Success, TaskResult::Success]);
    }
}

#[tokio::test]
async fn runs_where_the_label_says_if_the_job_names_no_image() {
    let job = "    runs-on: test
    container: ${{ vars.nothing }}
    steps: [{ run: echo here }]
";

    let report = run("own-none", job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.log_of(0), ["here"]);
}

#[tokio::test]
async fn says_why_it_cannot_tell_which_container_to_use() {
    for (name, container) in [
        ("own-image", "${{ nothing() }}"),
        ("own-env", "{ image: a, env: { A: '${{ nothing() }}' } }"),
    ] {
        let job =
            format!("    runs-on: test\n    container: {container}\n    steps: [{{ run: x }}]\n");

        let report = run(name, &job, NO_ENGINE).await;

        assert_eq!(report.result(), TaskResult::Failure);
        let why = "the function `nothing` is not supported yet";
        assert!(
            report.lines.iter().any(|l| l.contains(why)),
            "{:?}",
            report.lines
        );
    }
}
