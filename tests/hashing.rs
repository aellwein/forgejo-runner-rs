// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! `hashFiles` in the steps of jobs. In a container it needs an engine, so that does nothing
//! unless `FORGEJO_RUNNER_TEST_ENGINE` names one.

mod common;

use std::{env, fmt::Write, time::Duration};

use common::{Report, run_task};
use forgejo_runner::proto::runner::{Result as TaskResult, Task};
use sha2::{Digest, Sha256};

const IMAGE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

/// The files are made by one step and hashed by the next ones.
const STEPS: &str = r#"
    steps:
      - run: |
          mkdir -p d/e
          printf b > d/e/b.lock
          printf c > c.lock
          printf x > other
          ln -s c.lock link.lock
          mkfifo pipe.lock
          ln -s d loop.lock
      - run: echo "${{ hashFiles('**/*.lock') }}"
      - if: hashFiles('**/*.lock', '!d') != ''
        env: { KEY: "${{ hashFiles('**/*.lock', '!d') }}" }
        run: echo "$KEY ${{ hashFiles('nothing') == '' }}"
      - if: hashFiles('nothing') != ''
        run: echo not-reached
      - run: echo "${{ hashFiles('--follow-symbolic-links', 'a') }}"
"#;

/// The hash of files with these contents, in this order.
fn expected(contents: &[&str]) -> String {
    let sums: Vec<u8> = contents.iter().flat_map(Sha256::digest).collect();
    let mut hex = String::new();
    for byte in Sha256::digest(sums) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

async fn run(name: &str, label: &str, socket: &str) -> Report {
    let job = format!("    runs-on: {label}{STEPS}");
    let task = Task::default();
    let limit = Duration::from_secs(60);
    let ignored = TaskResult::Unspecified;
    run_task(name, &job, limit, ignored, task, (IMAGE, socket)).await
}

fn assert_hashed(report: &Report) {
    assert_eq!(report.result(), TaskResult::Failure);
    let (ran, skipped, failed) = (
        TaskResult::Success,
        TaskResult::Skipped,
        TaskResult::Failure,
    );
    assert_eq!(
        report.steps(),
        [ran, ran, ran, skipped, failed],
        "{:?}",
        report.lines
    );
    // `c.lock`, then `d/e/b.lock`, then the link, which counts as the file it leads to.
    assert_eq!(report.log_of(1), [expected(&["c", "b", "c"])]);
    assert_eq!(
        report.log_of(2),
        [format!("{} true", expected(&["c", "c"]))]
    );
    let why = "options of `hashFiles` are not supported yet";
    assert!(
        report.lines.iter().any(|l| l.contains(why)),
        "{:?}",
        report.lines
    );
}

#[tokio::test]
async fn hashes_the_files_of_a_job_on_the_host() {
    assert_hashed(&run("hash-host", "test", "/nonexistent/engine.sock").await);
}

#[tokio::test]
async fn hashes_the_files_of_a_job_in_a_container() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    assert_hashed(&run("hash-boxed", "boxed", &socket).await);
}

#[tokio::test]
async fn says_what_the_image_of_a_job_lacks() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let job = r#"    runs-on: boxed
    steps:
      - run: touch a; rm "$(command -v sha256sum)"
      - run: echo "${{ hashFiles('a') }}"
      - if: always()
        run: rm "$(command -v find)"
      - if: always()
        run: echo "${{ hashFiles('a') }}"
"#;
    let task = Task::default();
    let limit = Duration::from_secs(60);
    let ignored = TaskResult::Unspecified;

    let report = run_task("hash-bare", job, limit, ignored, task, (IMAGE, &socket)).await;

    for tool in ["sha256sum", "find"] {
        let why = format!("`{tool}` failed in the container");
        assert!(
            report.lines.iter().any(|l| l.contains(&why)),
            "{:?}",
            report.lines
        );
    }
}
