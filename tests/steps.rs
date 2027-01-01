// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs jobs with real shell scripts on the host, against a server that records the reports.

mod common;

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use common::{Report, run_task};
use forgejo_runner::proto::runner::{Result as TaskResult, Task, TaskNeed};
use prost_types::{Struct, Value, value::Kind};

/// No test on the host needs a container engine, and none shall find one.
const NO_ENGINE: (&str, &str) = ("none", "/nonexistent/engine.sock");

/// Runs the job `job`, written as the body of a YAML mapping, and returns what was reported.
/// The server answers reports of the running task with `server_result`.
async fn run_job(name: &str, job: &str, timeout: Duration, server_result: TaskResult) -> Report {
    let task = Task::default();
    run_task(name, job, timeout, server_result, task, NO_ENGINE).await
}

async fn run(name: &str, job: &str) -> Report {
    run_job(name, job, Duration::from_secs(30), TaskResult::Unspecified).await
}

#[tokio::test]
async fn runs_the_steps_and_reports_each_one() {
    let report = run(
        "steps",
        r#"    runs-on: test
    env: { GREETING: hello }
    steps:
      - run: |
          echo "$GREETING" > file
          echo to-stderr >&2
          echo "$CI"
      - run: cat file; env
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success);
    assert_eq!(report.steps(), [TaskResult::Success, TaskResult::Success]);
    assert_eq!(report.log_of(0), ["to-stderr", "true"]);
    let environment = report.log_of(1);
    assert_eq!(environment[0], "hello", "the steps share the workspace");
    // The tests run with variables of cargo, which stand for the secrets of the runner.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(!environment.iter().any(|line| line.starts_with("CARGO")));
    assert!(
        !report.work_dir.join("7").exists(),
        "the workspace is removed"
    );
}

#[tokio::test]
async fn gives_every_job_the_configured_variables() {
    let report = run(
        "job-env",
        r#"    runs-on: test
    steps:
      - run: echo "$EVERY_JOB ${{ env.EVERY_JOB }} $CI"
      - run: echo "$EVERY_JOB"
        env: { EVERY_JOB: from-the-step }
      - run: echo "EVERY_JOB=from-a-step" >> "$GITHUB_ENV"
      - run: echo "$EVERY_JOB"
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success);
    // What the runner itself says about the job is not up to the configuration.
    assert_eq!(report.log_of(0), ["configured configured true"]);
    assert_eq!(report.log_of(1), ["from-the-step"]);
    assert_eq!(report.log_of(3), ["from-a-step"]);
}

#[tokio::test]
async fn evaluates_the_environment_and_time_limits_from_expressions() {
    let report = run(
        "deferred",
        r#"    runs-on: test
    env: ${{ fromJSON('{"SHARED":"job","PORT":80}') }}
    timeout-minutes: ${{ 5 }}
    steps:
      - run: echo "$SHARED $PORT"
      - run: echo "$SHARED $OWN"
        env: ${{ fromJSON(format('{{"OWN":"{0}"}}', env.SHARED)) }}
        timeout-minutes: ${{ '1' }}
      - run: sleep 30
        timeout-minutes: ${{ '0' }}
      - if: always()
        run: echo x
        env: ${{ 'text' }}
      - if: always()
        run: echo x
        timeout-minutes: ${{ 'soon' }}
"#,
    )
    .await;

    assert_eq!(report.log_of(0), ["job 80"]);
    assert_eq!(report.log_of(1), ["job job"]);
    assert_eq!(
        report.steps(),
        [
            TaskResult::Success,
            TaskResult::Success,
            TaskResult::Failure,
            TaskResult::Failure,
            TaskResult::Failure
        ],
        "{:?}",
        report.lines
    );
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.contains("`env` must come to names with plain values"))
    );
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.contains("whole number of minutes"))
    );
}

#[tokio::test]
async fn refuses_a_job_whose_time_limit_is_no_number() {
    let report = run(
        "bad-limit",
        "    runs-on: test\n    timeout-minutes: ${{ 'soon' }}\n    steps: [{ run: x }]\n",
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.contains("whole number of minutes"))
    );
}

#[tokio::test]
async fn skips_the_steps_after_a_failure() {
    let report = run(
        "failure",
        r#"    runs-on: [test]
    steps:
      - run: exit 3
        continue-on-error: true
      - run: |
          false
          echo not-reached
      - run: echo skipped
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(
        report.steps(),
        [
            TaskResult::Failure,
            TaskResult::Failure,
            TaskResult::Skipped
        ]
    );
    assert!(!report.lines.iter().any(|line| line == "not-reached"));
}

#[tokio::test]
async fn stops_a_job_that_takes_too_long() {
    let started = Instant::now();
    let report = run_job(
        "timeout",
        "    runs-on: test\n    steps: [{ run: sleep 60 }, { run: echo after }]\n",
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(report.steps(), [TaskResult::Failure, TaskResult::Skipped]);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Timed out"))
    );
}

#[tokio::test]
async fn stops_a_job_that_the_server_cancels() {
    let started = Instant::now();
    let report = run_job(
        "cancel",
        "    runs-on: test\n    steps: [{ run: sleep 60 }, { run: echo after }]\n",
        Duration::from_secs(120),
        TaskResult::Cancelled,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Cancelled);
    assert_eq!(
        report.steps(),
        [TaskResult::Cancelled, TaskResult::Cancelled]
    );
}

#[tokio::test]
async fn keeps_background_processes_until_the_job_ends() {
    let started = Instant::now();
    let report = run(
        "background",
        r#"    runs-on: test
    steps:
      - run: |
          sleep 60 &
          echo $! > pid
          echo $!
      - run: kill -0 "$(cat pid)" && echo alive
"#,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Success);
    assert_eq!(report.log_of(1), ["alive"]);
    let pid = &report.log_of(0)[0];
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    // The kill at the end of the job takes a moment to have its effect.
    for _ in 0..500 {
        if !alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive(), "the job left a process behind");
}

#[tokio::test]
async fn runs_scripts_with_other_shells() {
    let report = run(
        "other-shells",
        r#"    runs-on: test
    defaults: { run: { shell: node } }
    steps:
      - run: console.log(['from', 'node'].join(' '))
      - shell: env MARK=custom sh {0}
        run: echo "$MARK"
      - shell: sh -c 'cat "$1"' sh {0}
        run: printed as it is
      - shell: missing-shell {0}
        run: x
"#,
    )
    .await;

    assert_eq!(report.log_of(0), ["from node"]);
    assert_eq!(report.log_of(1), ["custom"]);
    assert_eq!(report.log_of(2), ["printed as it is"]);
    assert_eq!(
        report.steps(),
        [
            TaskResult::Success,
            TaskResult::Success,
            TaskResult::Success,
            TaskResult::Failure
        ],
        "{:?}",
        report.lines
    );
}

#[tokio::test]
async fn honours_the_shell_and_the_working_directory() {
    let report = run(
        "shells",
        r#"    runs-on: test
    steps:
      - run: mkdir inner && echo found > inner/file
        shell: sh
      - run: cat file; false | true
        shell: bash
        working-directory: inner
        continue-on-error: true
      - run: x
        working-directory: missing
"#,
    )
    .await;

    assert_eq!(
        report.steps(),
        [
            TaskResult::Success,
            TaskResult::Failure,
            TaskResult::Failure
        ]
    );
    assert_eq!(report.log_of(1), ["found"]);
    assert!(report.log_of(2)[0].starts_with("Cannot run the step"));
}

#[tokio::test]
async fn keeps_what_a_step_writes_while_it_is_stopped() {
    let report = run_job(
        "last-words",
        r#"    runs-on: test
    steps:
      - run: |
          trap 'sleep 0.2; echo stopping; exit 1' TERM
          sleep 60 & wait
"#,
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(report.log_of(0).iter().any(|line| line == "stopping"));
}

#[tokio::test]
async fn kills_a_step_that_does_not_stop() {
    let started = Instant::now();
    let report = run_job(
        "stubborn",
        "    runs-on: test\n    steps: [{ run: \"trap '' TERM; sleep 60\" }]\n",
        Duration::from_secs(1),
        TaskResult::Unspecified,
    )
    .await;

    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(report.result(), TaskResult::Failure);
}

#[tokio::test]
async fn reads_what_is_written_after_a_step_ended() {
    let report = run(
        "late",
        "    runs-on: test\n    steps: [{ run: '(sleep 0.2; echo late) &' }]\n",
    )
    .await;

    assert_eq!(report.log_of(0), ["late"]);
}

#[tokio::test]
async fn fails_a_job_without_a_workspace() {
    let name = "no-workspace";
    let in_the_way =
        std::env::temp_dir().join(format!("runner-test-{name}-{}", std::process::id()));
    std::fs::write(&in_the_way, "a file").unwrap();

    let report = run(name, "    runs-on: test\n    steps: [{ run: x }]\n").await;
    std::fs::remove_file(in_the_way).unwrap();

    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Cannot create the workspace"))
    );
}

#[tokio::test]
async fn fails_a_job_it_cannot_run() {
    for (name, job, reason) in [
        (
            "container",
            "    runs-on: boxed\n    steps: [{ run: x }]\n",
            "Cannot start the container: cannot connect to the container engine",
        ),
        (
            "label",
            "    runs-on: other\n    steps: [{ run: x }]\n",
            "No label",
        ),
        (
            "expression",
            "    runs-on: test\n    steps: [{ run: 'echo ${{ jobs.os }}' }]\n",
            "the context `jobs` is not available",
        ),
        (
            "empty-step",
            "    runs-on: test\n    steps: [{ name: nothing }]\n",
            "a step without one of `run` and `uses`",
        ),
    ] {
        let report = run(name, job).await;
        assert_eq!(report.result(), TaskResult::Failure);
        assert!(
            report.lines.iter().any(|line| line.contains(reason)),
            "{name}: {:?}",
            report.lines
        );
    }
}

fn text(value: &str) -> Value {
    Value {
        kind: Some(Kind::StringValue(value.to_owned())),
    }
}

/// A task with a token, a secret, a variable and a needed job.
fn task_with_contexts() -> Task {
    let context = [("token", "task-token-value"), ("ref_name", "main")];
    Task {
        context: Some(Struct {
            fields: context
                .iter()
                .map(|(name, value)| ((*name).to_owned(), text(value)))
                .collect(),
        }),
        secrets: [("PASSWORD".to_owned(), "hunter2-secret".to_owned())].into(),
        vars: [("REGION".to_owned(), "north".to_owned())].into(),
        needs: [(
            "build".to_owned(),
            TaskNeed {
                outputs: [("version".to_owned(), "1.2.3".to_owned())].into(),
                result: TaskResult::Success.into(),
            },
        )]
        .into(),
        ..Task::default()
    }
}

async fn run_with_contexts(name: &str, job: &str) -> Report {
    run_task(
        name,
        job,
        Duration::from_secs(30),
        TaskResult::Unspecified,
        task_with_contexts(),
        NO_ENGINE,
    )
    .await
}

#[tokio::test]
async fn evaluates_expressions_and_conditions() {
    let report = run_with_contexts(
        "expressions",
        r#"    runs-on: ${{ 'test' }}
    env:
      VERSION: ${{ needs.build.outputs.version }}
      BOTH: v${{ needs.build.outputs.version }}-${{ vars.REGION }}
    steps:
      - run: echo "$BOTH ${{ env.VERSION }} $GITHUB_REF_NAME ${{ github.ref_name }}"
      - run: echo not-reached
        if: vars.REGION == 'south'
      - run: exit 1
        id: broken
        continue-on-error: true
      - run: echo "${{ steps.broken.outcome }} ${{ steps.broken.conclusion }}"
      - run: exit 1
      - run: echo not-reached
      - run: echo "${{ job.status }}"
        if: failure()
"#,
    )
    .await;

    use TaskResult::{Failure, Skipped, Success};
    assert_eq!(report.result(), Failure);
    assert_eq!(
        report.steps(),
        [
            Success, Skipped, Failure, Success, Failure, Skipped, Success
        ]
    );
    assert_eq!(report.log_of(0), ["v1.2.3-north 1.2.3 main main"]);
    assert_eq!(report.log_of(3), ["failure success"]);
    assert_eq!(report.log_of(6), ["failure"]);
}

#[tokio::test]
async fn passes_on_what_steps_write_to_the_files() {
    let report = run_with_contexts(
        "files",
        r#"    runs-on: test
    outputs:
      greeting: ${{ steps.first.outputs.greeting }}
      leak: ${{ secrets.PASSWORD }}
    steps:
      - id: first
        run: |
          echo "greeting=hello" >> "$GITHUB_OUTPUT"
          printf 'MANY<<END\none\ntwo\nEND\n' >> "$GITHUB_ENV"
          echo "GITHUB_SHA=forged" >> "$FORGEJO_ENV"
          mkdir bin && printf '#!/bin/sh\necho from-the-tool\n' > bin/tool && chmod +x bin/tool
          echo "$PWD/bin" >> "$GITHUB_PATH"
      - run: |
          echo "$MANY"
          tool
          echo "${{ steps.first.outputs.greeting }} ${GITHUB_SHA:-unset}"
      - run: echo nonsense >> "$GITHUB_OUTPUT"
"#,
    )
    .await;

    assert_eq!(
        report.log_of(1),
        ["one", "two", "from-the-tool", "hello unset"]
    );
    assert_eq!(report.steps()[2], TaskResult::Failure);
    assert_eq!(
        report.outputs,
        BTreeMap::from([("greeting".to_owned(), "hello".to_owned())])
    );
}

#[tokio::test]
async fn hides_secrets() {
    let report = run_with_contexts(
        "secrets",
        r#"    runs-on: test
    steps:
      - run: |
          echo "${{ secrets.PASSWORD }} ${{ secrets.GITHUB_TOKEN }} ${{ github.token }}"
          echo '${{ toJSON(github) }}'
          echo "::add-mask::made-up-later"
          echo "it was made-up-later"
          echo "::set-output name=a::b"
"#,
    )
    .await;

    let log = report.lines.join("\n");
    for secret in ["hunter2-secret", "task-token-value", "made-up-later"] {
        assert!(!log.contains(secret), "{secret} shows in {log}");
    }
    assert_eq!(report.log_of(0)[0], "*** *** ***");
    assert!(log.contains("it was ***"));
    assert!(log.contains("The command set-output is not supported"));
}

#[tokio::test]
async fn still_cleans_up_after_a_cancellation() {
    let report = run_job(
        "cleanup",
        r#"    runs-on: test
    steps:
      - run: sleep 60
      - run: echo not-reached
      - run: sleep 0.3; echo cleaned
        if: always()
      - run: echo also
        if: ${{ cancelled() }}
"#,
        Duration::from_secs(120),
        TaskResult::Cancelled,
    )
    .await;

    use TaskResult::{Cancelled, Success};
    assert_eq!(report.result(), Cancelled);
    assert_eq!(report.steps(), [Cancelled, Cancelled, Success, Success]);
    assert_eq!(report.log_of(2), ["cleaned"]);
}

#[tokio::test]
async fn skips_a_job_whose_condition_is_false() {
    let report = run(
        "skipped",
        "    runs-on: test\n    if: false\n    steps: [{ run: exit 1 }]\n",
    )
    .await;

    assert_eq!(report.result(), TaskResult::Skipped);
}

#[tokio::test]
async fn skips_a_job_that_needs_a_skipped_job() {
    let mut task = task_with_contexts();
    task.needs.get_mut("build").unwrap().result = TaskResult::Skipped.into();
    for (name, condition, expected) in [
        ("needs-skipped", "true", TaskResult::Skipped),
        ("needs-skipped-none", "failure()", TaskResult::Skipped),
        ("needs-skipped-always", "always()", TaskResult::Success),
    ] {
        let job =
            format!("    runs-on: test\n    if: {condition}\n    steps: [{{ run: 'true' }}]\n");
        let report = run_task(
            name,
            &job,
            Duration::from_secs(30),
            TaskResult::Unspecified,
            task.clone(),
            NO_ENGINE,
        )
        .await;
        assert_eq!(report.result(), expected, "{condition}");
    }
}

#[tokio::test]
async fn fails_where_an_expression_is_wrong() {
    let report = run(
        "bad-env",
        "    runs-on: test\n    env: { A: '${{ nothing }}' }\n    steps: [{ run: 'true' }]\n",
    )
    .await;
    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Cannot set the environment"))
    );

    let report = run(
        "bad-step",
        r#"    runs-on: test
    outputs: { broken: '${{ nothing }}' }
    steps:
      - run: 'true'
        working-directory: ${{ 'a' }
      - run: echo "::debug::hidden"
        if: always()
        timeout-minutes: 1
"#,
    )
    .await;
    assert_eq!(report.steps(), [TaskResult::Failure, TaskResult::Success]);
    assert!(report.log_of(0)[0].starts_with("Cannot run the step"));
    assert!(report.log_of(1).is_empty());
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Cannot set the output"))
    );
}

#[tokio::test]
async fn gives_up_on_an_engine_that_does_not_answer() {
    let socket = std::env::temp_dir().join(format!("silent-engine-{}", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    // Connections are accepted by the system, and nobody reads them.
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let job = "    runs-on: boxed\n    steps: [{ run: 'true' }]\n";
    let engine = ("image", socket.to_str().unwrap());

    let report = run_task(
        "silent",
        job,
        Duration::from_secs(1),
        TaskResult::Unspecified,
        Task::default(),
        engine,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Timed out while starting"))
    );
}

#[tokio::test]
async fn knows_that_a_needed_job_failed() {
    let mut task = task_with_contexts();
    task.needs.get_mut("build").unwrap().result = TaskResult::Failure.into();
    let job = r#"    runs-on: test
    if: failure()
    steps:
      - run: 'true'
        id: skipped
        if: false
      - run: echo "${{ steps.skipped.outcome }}"
"#;

    let report = run_task(
        "needs-failed",
        job,
        Duration::from_secs(30),
        TaskResult::Unspecified,
        task,
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.log_of(1), ["skipped"]);
}

#[tokio::test]
async fn says_that_a_condition_of_a_job_is_wrong() {
    let report = run(
        "bad-condition",
        "    runs-on: test\n    if: '1 +'\n    steps: [{ run: 'true' }]\n",
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.starts_with("Cannot run this job"))
    );
}

#[tokio::test]
async fn gives_steps_the_token_of_the_instance_and_masks_it() {
    let token = Value {
        kind: Some(Kind::StringValue("made-up-runtime-token".to_owned())),
    };
    let task = Task {
        context: Some(Struct {
            fields: [("forgejo_runtime_token".to_owned(), token)].into(),
        }),
        ..Task::default()
    };
    let job = r#"    runs-on: test
    steps:
      - run: |
          echo "$ACTIONS_RUNTIME_TOKEN"
          echo "${ACTIONS_RUNTIME_URL#"$ACTIONS_RESULTS_URL"}"
"#;

    let report = run_task(
        "services",
        job,
        Duration::from_secs(30),
        TaskResult::Unspecified,
        task,
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.log_of(0), ["***", "/api/actions_pipeline/"]);
}

#[tokio::test]
async fn gives_a_job_a_url_of_its_own_for_the_cache() {
    let repository = Value {
        kind: Some(Kind::StringValue("o/r".to_owned())),
    };
    let task = Task {
        context: Some(Struct {
            fields: [("repository".to_owned(), repository)].into(),
        }),
        ..Task::default()
    };
    let job = r#"    runs-on: test
    steps:
      - run: |
          node -e 'fetch(process.env.ACTIONS_CACHE_URL + "_apis/artifactcache/cache?keys=a&version=v")
            .then((found) => console.log(found.status))'
          echo "$ACTIONS_CACHE_URL"
"#;

    let report = run_task(
        "cache",
        job,
        Duration::from_secs(30),
        TaskResult::Unspecified,
        task,
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.log_of(0)[0], "204", "{:?}", report.lines);
    assert!(report.log_of(0)[1].ends_with("/***/"), "{:?}", report.lines);
}

#[tokio::test]
async fn runs_the_combination_of_a_matrix_that_the_task_holds() {
    let report = run(
        "matrix",
        r#"    runs-on: '${{ matrix.label }}'
    strategy:
      matrix: { label: [test], version: [2] }
      fail-fast: false
    env: { VERSION: 'v${{ matrix.version }}' }
    steps:
      - if: matrix.version == 2
        run: echo "$VERSION ${{ matrix.label }} ${{ strategy.fail-fast }} ${{ strategy.max-parallel }}"
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.log_of(0), ["v2 test false 4"]);
}

#[tokio::test]
async fn sends_the_summaries_of_the_steps_without_secrets() {
    let report = run(
        "summaries",
        r#"    runs-on: test
    steps:
      - run: |
          echo '::add-mask::hidden-value'
          echo '# One' >> "$GITHUB_STEP_SUMMARY"
          echo 'hidden-value' >> "$FORGEJO_STEP_SUMMARY"
      - run: echo nothing
      - run: |
          echo gone >> "$GITHUB_STEP_SUMMARY"
          rm "$GITHUB_STEP_SUMMARY"
      - run: mkfifo "$GITHUB_STEP_SUMMARY.pipe" && mv "$GITHUB_STEP_SUMMARY.pipe" "$GITHUB_STEP_SUMMARY"
      - run: head -c 1100000 /dev/zero | tr '\0' x >> "$GITHUB_STEP_SUMMARY"
"#,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    let summaries: Vec<_> = report.summaries.clone().into_iter().collect();
    assert_eq!(summaries, [(0, "# One\n***\n".to_owned())]);
    let why = "Cannot read the summary of the step: not a file of at most 1 MiB";
    let said = |index: usize| report.log_of(index).iter().any(|line| line == why);
    assert!(said(3) && said(4), "{:?}", report.lines);
}
