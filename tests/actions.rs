// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs jobs that use actions, which are fetched from a server that serves real repositories
//! with `git upload-pack`.

mod common;

use std::{
    env, fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio, id},
    time::Duration,
};

use common::{Report, run_task};
use forgejo_runner::{
    engine::Engine,
    proto::runner::{Result as TaskResult, Task},
};
use prost_types::{Struct, Value, value::Kind};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The token of the job, which only the server of the job may see.
const TOKEN: &str = "not-a-real-job-token";
/// `token:not-a-real-job-token`, as HTTP basic authentication sends it.
const AUTHORIZATION: &str = "Basic dG9rZW46bm90LWEtcmVhbC1qb2ItdG9rZW4=";
const NO_ENGINE: (&str, &str) = ("none", "/nonexistent/engine.sock");
/// An image with `node`.
const NODE_IMAGE: &str =
    "node:26-alpine@sha256:5f34ae846dc28d3666d2929d94301a3cf79ca946c36f467525ee869dfb171e33";

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {arguments:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Repositories under one directory, served like a forge does.
struct Forge {
    root: PathBuf,
    server: MockServer,
}

fn packet(line: &str) -> String {
    format!("{:04x}{line}", line.len() + 4)
}

fn serve(root: &Path, private: bool, delay: Duration, request: &Request) -> ResponseTemplate {
    let header = |name: &str| request.headers.get(name).and_then(|v| v.to_str().ok());
    if private && header("authorization") != Some(AUTHORIZATION) {
        return ResponseTemplate::new(401).insert_header("www-authenticate", "Basic realm=\"git\"");
    }
    let path = request.url.path().trim_start_matches('/');
    let (repository, advertise) = match path.strip_suffix("/info/refs") {
        Some(repository) => (repository, true),
        None => (path.strip_suffix("/git-upload-pack").unwrap(), false),
    };
    let directory = root.join(repository);
    if !directory.is_dir() {
        return ResponseTemplate::new(404);
    }
    let protocol = header("git-protocol").unwrap_or_default();
    let mut command = Command::new("git");
    command.args(["upload-pack", "--stateless-rpc"]);
    if advertise {
        command.arg("--advertise-refs");
    }
    let mut child = command
        .arg(&directory)
        .env("GIT_PROTOCOL", protocol)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&request.body)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let mut body = Vec::new();
    let kind = if advertise {
        if !protocol.contains("version=2") {
            body.extend(packet("# service=git-upload-pack\n").into_bytes());
            body.extend(b"0000");
        }
        "advertisement"
    } else {
        "result"
    };
    body.extend(output.stdout);
    ResponseTemplate::new(200)
        .set_delay(delay)
        .set_body_raw(body, &format!("application/x-git-upload-pack-{kind}"))
}

impl Forge {
    async fn start(name: &str, private: bool, delay: Duration) -> Self {
        let root = env::temp_dir().join(format!("runner-forge-{name}-{}", id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let server = MockServer::start().await;
        let served = root.clone();
        Mock::given(wiremock::matchers::any())
            .respond_with(move |request: &Request| serve(&served, private, delay, request))
            .mount(&server)
            .await;
        Self { root, server }
    }

    /// Creates the repository `name` with `files`, committed on `main` and tagged `v1`.
    fn repository(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let directory = self.root.join(name);
        fs::create_dir_all(&directory).unwrap();
        git(&directory, &["init", "-q", "-b", "main"]);
        for (file, content) in files {
            let file = directory.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        commit(&directory);
        git(&directory, &["tag", "-a", "-m", "release", "v1"]);
        directory
    }

    /// Runs `job` as a task of this forge.
    async fn run(&self, name: &str, job: &str, boxed: (&str, &str)) -> Report {
        run_with(
            name,
            job,
            &self.server.uri(),
            Duration::from_secs(60),
            boxed,
        )
        .await
    }
}

fn commit(directory: &Path) {
    git(directory, &["add", "-A"]);
    git(
        directory,
        &["commit", "-q", "--no-gpg-sign", "-m", "change"],
    );
}

async fn run_with(
    name: &str,
    job: &str,
    server: &str,
    timeout: Duration,
    boxed: (&str, &str),
) -> Report {
    let context = [
        ("server_url", server),
        ("forgejo_default_actions_url", server),
        ("token", TOKEN),
    ];
    run_as(name, job, &context, timeout, boxed).await
}

/// Runs `job` as a task whose `github` context is `context`.
async fn run_as(
    name: &str,
    job: &str,
    context: &[(&str, &str)],
    timeout: Duration,
    boxed: (&str, &str),
) -> Report {
    let text = |value: &str| Value {
        kind: Some(Kind::StringValue(value.to_owned())),
    };
    let context = Struct {
        fields: context
            .iter()
            .map(|&(name, value)| (name.to_owned(), text(value)))
            .collect(),
    };
    let task = Task {
        context: Some(context),
        ..Task::default()
    };
    run_task(name, job, timeout, TaskResult::Unspecified, task, boxed).await
}

fn assert_logged(report: &Report, text: &str) {
    assert!(
        report.lines.iter().any(|line| line.contains(text)),
        "{text:?} is not in {:?}",
        report.lines
    );
}

/// An action that shows what each of its programs gets and passes on.
const GREET: &[(&str, &str)] = &[
    (
        "action.yml",
        r"
inputs:
  who-to greet: { default: world }
  token: { default: '${{ github.token }}' }
  punctuation:
runs:
  using: node20
  pre: scripts/pre.js
  main: scripts/main.js
  post: scripts/post.js
",
    ),
    (
        "scripts/pre.js",
        r"
const fs = require('fs');
console.log('pre ' + process.env['INPUT_WHO-TO_GREET']);
fs.appendFileSync(process.env.GITHUB_STATE, 'from_pre=1\n');
",
    ),
    (
        "scripts/main.js",
        r"
const fs = require('fs');
const env = process.env;
console.log('hello ' + env['INPUT_WHO-TO_GREET'] + env.INPUT_PUNCTUATION);
console.log('state ' + env.STATE_from_pre);
console.log('token ' + env.INPUT_TOKEN);
console.log('ref ' + env.GITHUB_ACTION_REPOSITORY + '@' + env.GITHUB_ACTION_REF);
console.log(fs.readFileSync(env.GITHUB_ACTION_PATH + '/link', 'utf8').trim());
console.log('::save-state name=from_main::2');
fs.appendFileSync(env.GITHUB_OUTPUT, 'greeted=' + env['INPUT_WHO-TO_GREET'] + '\n');
",
    ),
    (
        "scripts/post.js",
        "console.log('post ' + process.env.STATE_from_pre + process.env.STATE_from_main);",
    ),
    ("data", "through a link"),
];

#[tokio::test]
async fn runs_the_programs_of_an_action_around_the_steps() {
    let forge = Forge::start("around", true, Duration::ZERO).await;
    let repository = forge.repository("tools/greet", GREET);
    symlink("data", repository.join("link")).unwrap();
    commit(&repository);
    git(&repository, &["tag", "-f", "-a", "-m", "release", "v1"]);

    let report = forge
        .run(
            "around",
            r#"    runs-on: test
    env: { NAME: Forgejo }
    steps:
      - id: greet
        uses: tools/greet@v1
        with: { who-to greet: "${{ env.NAME }}", punctuation: "!" }
      - run: echo "after ${{ steps.greet.outputs.greeted }}"
      - uses: tools/greet@v1
"#,
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(
        report.log_of(0),
        [
            "hello Forgejo!",
            "state 1",
            // The token is a secret, also as an input.
            "token ***",
            "ref tools/greet@v1",
            "through a link",
        ]
    );
    assert_eq!(report.log_of(1), ["after Forgejo"]);
    assert_eq!(report.log_of(2)[0], "hello worldundefined");
    let order: Vec<&str> = report
        .lines
        .iter()
        .map(String::as_str)
        .filter(|line| line.starts_with("pre ") || line.starts_with("post "))
        .collect();
    assert_eq!(order, ["pre Forgejo", "pre world", "post 12", "post 12"]);
    assert!(!report.work_dir.join("7").exists());
}

fn action(runs: &str) -> String {
    format!("runs: {{ using: node20, {runs} }}")
}

#[tokio::test]
async fn cleans_up_only_what_ran_and_fails_if_that_fails() {
    let forge = Forge::start("cleanup", false, Duration::ZERO).await;
    let manifest = action("main: main.js, post: post.js");
    forge.repository(
        "tools/broken",
        &[
            ("sub/action/action.yaml", &manifest),
            ("sub/action/main.js", "console.log('main')"),
            (
                "sub/action/post.js",
                "console.log('post'); process.exit(1);",
            ),
        ],
    );

    let report = forge
        .run(
            "cleanup",
            r"    runs-on: test
    steps:
      - uses: tools/broken/sub/action@main
      - uses: tools/broken/sub/action@main
        if: false
",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
    assert_eq!(report.steps(), [TaskResult::Success, TaskResult::Skipped]);
    let posts = report.lines.iter().filter(|line| *line == "post").count();
    assert_eq!(posts, 1);
}

#[tokio::test]
async fn fetches_a_commit_and_follows_the_conditions_of_an_action() {
    let forge = Forge::start("commit", false, Duration::ZERO).await;
    let manifest =
        action("pre: main.js, pre-if: 'false', main: main.js, post: main.js, post-if: failure()");
    let repository = forge.repository(
        "tools/quiet",
        &[("action.yml", &manifest), ("main.js", "console.log('ran')")],
    );
    git(
        &repository,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    let commit = git(&repository, &["rev-parse", "HEAD"]);
    // The forge may be named in full.
    let uses = format!("{}/tools/quiet@{commit}", forge.server.uri());

    let job = format!("    runs-on: test\n    steps: [{{ uses: '{uses}' }}]\n");
    let report = forge.run("commit", &job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.lines.iter().filter(|line| *line == "ran").count(), 1);
}

#[tokio::test]
async fn says_why_it_cannot_use_an_action() {
    let forge = Forge::start("cannot", false, Duration::ZERO).await;
    forge.repository("tools/empty", &[("README", "nothing")]);
    forge.repository("tools/docker", &[("action.yml", "runs: { using: go }")]);

    let broken = forge.repository("tools/binary", &[("README", "nothing")]);
    fs::write(broken.join("action.yml"), [0xff, 0xfe]).unwrap();
    commit(&broken);

    for (name, uses, reason) in [
        ("repository", "tools/none@v1", "cannot fetch it"),
        ("ref", "tools/empty@v2", "no tag, branch or commit \"v2\""),
        ("text", "tools/binary@main", "cannot read the repository"),
        ("manifest", "tools/empty@v1", "it has no `action.yml`"),
        ("kind", "tools/docker@v1", "\"go\" are not supported yet"),
    ] {
        let job = format!("    runs-on: test\n    steps: [{{ uses: {uses} }}]\n");
        let report = forge.run(name, &job, NO_ENGINE).await;

        assert_eq!(report.result(), TaskResult::Failure);
        assert_logged(&report, &format!("Cannot use the action {uses}: "));
        assert_logged(&report, reason);
    }
}

#[tokio::test]
async fn reports_what_goes_wrong_after_the_steps() {
    let forge = Forge::start("after", false, Duration::ZERO).await;
    let wrong = action("main: main.js, post: main.js, post-if: jobs.os");
    let failing = action("main: main.js, post: fail.js");
    for (name, manifest) in [("tools/wrong", &wrong), ("tools/failing", &failing)] {
        forge.repository(
            name,
            &[
                ("action.yml", manifest),
                ("main.js", ""),
                ("fail.js", "process.exit(1)"),
            ],
        );
    }

    let ignored = forge
        .run(
            "ignored",
            "    runs-on: test\n    steps: [{ uses: tools/failing@v1, continue-on-error: true }]\n",
            NO_ENGINE,
        )
        .await;
    assert_eq!(ignored.result(), TaskResult::Success, "{:?}", ignored.lines);

    let wrong = forge
        .run(
            "wrong",
            "    runs-on: test\n    steps: [{ uses: tools/wrong@v1 }]\n",
            NO_ENGINE,
        )
        .await;
    assert_eq!(wrong.result(), TaskResult::Failure);
    assert_logged(&wrong, "Cannot run it: ");
}

#[tokio::test]
async fn takes_actions_from_its_instance_if_no_other_is_named() {
    let forge = Forge::start("default", false, Duration::ZERO).await;
    let manifest = action("main: main.js");
    forge.repository("tools/here", &[("action.yml", &manifest), ("main.js", "")]);

    let report = run_as(
        "default",
        "    runs-on: test\n    steps: [{ uses: tools/here@v1 }]\n",
        &[("server_url", &forge.server.uri())],
        Duration::from_secs(60),
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
}

#[tokio::test]
async fn fails_a_job_whose_action_cannot_be_unpacked() {
    let forge = Forge::start("unpack", false, Duration::ZERO).await;
    let manifest = action("main: main.js");
    let repository = forge.repository("tools/long", &[("action.yml", &manifest)]);
    // A name that no file system takes, so it only ever exists in the repository.
    let blob = git(&repository, &["rev-parse", "HEAD:action.yml"]);
    let entry = format!("100644,{blob},{}", "n".repeat(300));
    git(
        &repository,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    git(
        &repository,
        &["commit", "-q", "--no-gpg-sign", "-m", "long"],
    );

    let report = forge
        .run(
            "unpack",
            "    runs-on: test\n    steps: [{ uses: tools/long@main }]\n",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_logged(&report, "Cannot use the action tools/long@main: ");
}

#[tokio::test]
async fn keeps_the_token_from_other_servers() {
    let other = Forge::start("other", true, Duration::ZERO).await;
    other.repository("tools/greet", GREET);
    let forge = Forge::start("own", false, Duration::ZERO).await;
    let uses = format!("{}/tools/greet@v1", other.server.uri());

    let job = format!("    runs-on: test\n    steps: [{{ uses: '{uses}' }}]\n");
    let report = forge.run("token", &job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
    let requests = other.server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn does_not_wait_longer_than_the_job_may_take() {
    let forge = Forge::start("slow", false, Duration::from_secs(3)).await;
    forge.repository("tools/slow", &[("action.yml", &action("main: main.js"))]);

    let report = run_with(
        "slow",
        "    runs-on: test\n    steps: [{ uses: tools/slow@v1 }]\n",
        &forge.server.uri(),
        Duration::from_millis(300),
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_logged(&report, "Timed out while fetching actions.");
}

/// A composite action that uses a JavaScript action and another composite action.
const OUTER: &str = r#"
inputs:
  name: { default: composite }
  token: { default: 'from-the-outer-action' }
outputs:
  greeted: { value: '${{ steps.greet.outputs.greeted }}' }
  inner: { value: '${{ steps.inner.outputs.said }}' }
runs:
  using: composite
  steps:
    - shell: sh
      run: |
        echo "input $INPUT_NAME ${{ inputs.name }}"
        echo "secrets '${{ secrets.GITHUB_TOKEN }}'"
        echo "from $GITHUB_ACTION_REPOSITORY@$GITHUB_ACTION_REF"
        echo "EXPORTED=by-${{ inputs.name }}" >> "$GITHUB_ENV"
        echo "$GITHUB_ACTION_PATH/bin" >> "$GITHUB_PATH"
    - run: tool "${{ github.action_path == env.GITHUB_ACTION_PATH }}"
    - id: greet
      uses: tools/greet@v1
      with: { who-to greet: '${{ inputs.name }}' }
    - id: inner
      uses: tools/inner@v1
    - if: false
      run: echo not-reached
"#;

const INNER: &str = r#"
outputs:
  said: { value: '${{ steps.say.outputs.said }}' }
runs:
  using: composite
  steps:
    - id: say
      run: |
        echo "inner sees ${INPUT_NAME:-nothing} and $EXPORTED"
        echo "said=deep" >> "$GITHUB_OUTPUT"
"#;

/// Creates the composite actions and those that they use.
fn create_composite_actions(forge: &Forge) {
    let greet = forge.repository("tools/greet", GREET);
    symlink("data", greet.join("link")).unwrap();
    commit(&greet);
    git(&greet, &["tag", "-f", "-a", "-m", "release", "v1"]);
    forge.repository("tools/inner", &[("action.yml", INNER)]);
    let outer = forge.repository(
        "tools/outer",
        &[
            ("action.yml", OUTER),
            ("bin/tool", "#!/bin/sh\necho \"tool $1\"\n"),
        ],
    );
    let tool = outer.join("bin/tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    commit(&outer);
    git(&outer, &["tag", "-f", "-a", "-m", "release", "v1"]);
}

/// Uses the composite action, and shows what it passes on.
fn composite_job(label: &str) -> String {
    format!(
        r#"    runs-on: {label}
    steps:
      - id: outer
        uses: tools/outer@v1
        with: {{ name: Forgejo }}
      - run: |
          echo "$EXPORTED ${{{{ steps.outer.outputs.greeted }}}} ${{{{ steps.outer.outputs.inner }}}}"
          tool later
"#
    )
}

fn assert_composite_ran(report: &Report) {
    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    let log = report.log_of(0);
    for line in [
        "input Forgejo Forgejo",
        "secrets ''",
        "from tools/outer@v1",
        "tool true",
        "hello Forgejoundefined",
        // A nested action gets its own token, not the input of the same name around it.
        "token ***",
        "inner sees nothing and by-Forgejo",
    ] {
        assert!(log.iter().any(|l| l == line), "{line:?} is not in {log:?}");
    }
    assert_eq!(report.log_of(1), ["by-Forgejo Forgejo deep", "tool later"]);
    let order: Vec<&str> = report
        .lines
        .iter()
        .map(String::as_str)
        .filter(|line| line.starts_with("pre ") || line.starts_with("post "))
        .collect();
    assert_eq!(order, ["pre Forgejo", "post 12"]);
}

#[tokio::test]
async fn runs_the_steps_of_composite_actions() {
    let forge = Forge::start("composite", false, Duration::ZERO).await;
    create_composite_actions(&forge);

    let report = forge
        .run("composite", &composite_job("test"), NO_ENGINE)
        .await;

    assert_composite_ran(&report);
    assert_eq!(report.steps(), [TaskResult::Success, TaskResult::Success]);
}

#[tokio::test]
async fn a_composite_action_has_a_status_of_its_own() {
    let forge = Forge::start("status", false, Duration::ZERO).await;
    forge.repository(
        "tools/fails",
        &[(
            "action.yml",
            r#"
runs:
  using: composite
  steps:
    - run: echo first
    - { id: soft, run: exit 1, continue-on-error: true }
    - run: echo "${{ steps.soft.outcome }} ${{ steps.soft.conclusion }}"
    - run: exit 1
    - run: echo not-reached
    - { if: failure(), run: echo cleaning }
"#,
        )],
    );

    let report = forge
        .run(
            "status",
            r"    runs-on: test
    steps:
      - run: exit 1
      - if: always()
        uses: tools/fails@v1
      - run: echo skipped
",
            NO_ENGINE,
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
    let log: Vec<&str> = report
        .log_of(1)
        .iter()
        .map(String::as_str)
        .filter(|line| !line.contains("exit"))
        .collect();
    assert_eq!(log, ["first", "failure success", "cleaning"]);
}

#[tokio::test]
async fn continues_after_a_composite_action_whose_programs_around_the_steps_fail() {
    let forge = Forge::start("soft", false, Duration::ZERO).await;
    let manifest = action("pre: fail.js, main: main.js, post: fail.js");
    forge.repository(
        "tools/fragile",
        &[
            ("action.yml", &manifest),
            ("main.js", "console.log('main')"),
            ("fail.js", "process.exit(1)"),
        ],
    );
    forge.repository(
        "tools/wraps",
        &[(
            "action.yml",
            "runs: { using: composite, steps: [{ uses: tools/fragile@v1 }] }",
        )],
    );

    let report = forge
        .run(
            "soft",
            r"    runs-on: test
    steps:
      - uses: tools/wraps@v1
        continue-on-error: true
",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_logged(&report, "Pre tools/fragile@v1");
    assert_logged(&report, "Post tools/fragile@v1");
}

#[tokio::test]
async fn evaluates_whether_to_continue_in_composite_actions() {
    let forge = Forge::start("deferred", false, Duration::ZERO).await;
    forge.repository(
        "tools/maybe",
        &[(
            "action.yml",
            r#"
inputs: { soft: {}, broken: {} }
runs:
  using: composite
  steps:
    - { id: a, run: exit 1, continue-on-error: "${{ inputs.soft == 'yes' }}" }
    - run: echo "${{ steps.a.conclusion }}"
    - { if: inputs.broken == 'yes', run: exit 1, continue-on-error: '${{ nothing }}' }
"#,
        )],
    );

    let report = forge
        .run(
            "deferred",
            r"    runs-on: test
    steps:
      - { uses: tools/maybe@v1, with: { soft: yes } }
      - { uses: tools/maybe@v1, with: { soft: yes, broken: yes } }
",
            NO_ENGINE,
        )
        .await;

    assert_eq!(
        report.steps(),
        [TaskResult::Success, TaskResult::Failure],
        "{:?}",
        report.lines
    );
    assert!(report.log_of(0).iter().any(|line| line == "success"));
    assert_logged(&report, "Cannot evaluate `continue-on-error`");
}

#[tokio::test]
async fn limits_the_time_of_a_composite_action_as_a_whole() {
    let forge = Forge::start("limit", false, Duration::ZERO).await;
    forge.repository(
        "tools/slow",
        &[(
            "action.yml",
            "runs: { using: composite, steps: [{ run: sleep 40 }, { run: sleep 40 }] }",
        )],
    );

    let report = forge
        .run(
            "limit",
            "    runs-on: test\n    steps: [{ uses: tools/slow@v1, timeout-minutes: 0 }]\n",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
    assert_logged(&report, "Timed out after");
}

#[tokio::test]
async fn refuses_actions_that_use_each_other_without_end() {
    let forge = Forge::start("endless", false, Duration::ZERO).await;
    forge.repository(
        "tools/self",
        &[(
            "action.yml",
            "runs: { using: composite, steps: [{ uses: tools/self@v1 }] }",
        )],
    );

    let report = forge
        .run(
            "endless",
            "    runs-on: test\n    steps: [{ uses: tools/self@v1 }]\n",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_logged(&report, "actions are nested more than 10 deep");
}

#[tokio::test]
async fn says_what_is_wrong_in_a_composite_action() {
    let forge = Forge::start("wrong", false, Duration::ZERO).await;
    forge.repository(
        "tools/wrong",
        &[(
            "action.yml",
            r#"
outputs:
  o: { value: '${{ jobs.os }}' }
runs:
  using: composite
  steps:
    - run: echo "${{ jobs.os }}"
"#,
        )],
    );

    let report = forge
        .run(
            "wrong",
            "    runs-on: test\n    steps: [{ uses: tools/wrong@v1 }]\n",
            NO_ENGINE,
        )
        .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_logged(&report, "Cannot run the step: ");
    assert_logged(&report, "Cannot set the output \"o\": ");
}

/// Needs a container engine, so it does nothing unless one is named.
#[tokio::test]
async fn runs_a_composite_action_in_a_container() {
    let Ok(engine) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("boxed-composite", false, Duration::ZERO).await;
    create_composite_actions(&forge);

    let report = forge
        .run(
            "boxed-composite",
            &composite_job("boxed"),
            (NODE_IMAGE, &engine),
        )
        .await;

    assert_composite_ran(&report);
}

/// Needs a container engine, so it does nothing unless one is named.
#[tokio::test]
async fn runs_an_action_in_a_container() {
    let Ok(engine) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("boxed", false, Duration::ZERO).await;
    let repository = forge.repository("tools/greet", GREET);
    symlink("data", repository.join("link")).unwrap();
    // Files keep their mode on the way into the container.
    let tool = repository.join("tool");
    fs::write(&tool, "#!/bin/sh\necho tool\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    commit(&repository);

    let report = forge
        .run(
            "boxed",
            r#"    runs-on: boxed
    steps:
      - uses: tools/greet@main
        with: { punctuation: "!" }
      - run: /tmp/forgejo-runner/7/actions/0/tool
"#,
            (NODE_IMAGE, &engine),
        )
        .await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.log_of(0)[0], "hello world!");
    assert_eq!(report.log_of(0)[4], "through a link");
    assert_eq!(report.log_of(1), ["tool"]);
}

/// Writes actions into the workspace, as a checkout would, and then uses them.
const LOCAL_JOB: &str = r#"
    steps:
      - name: Write the actions
        run: |
          mkdir -p .forgejo/actions/outer deeper js
          # Written with %, or the expressions would be evaluated by this step.
          tr '%' '$' > .forgejo/actions/outer/action.yml <<'END'
          inputs:
            name: { default: local }
          outputs:
            said: { value: '%{{ steps.deeper.outputs.said }}' }
          runs:
            using: composite
            steps:
              - run: echo "hi %{{ inputs.name }} in $(basename "$GITHUB_ACTION_PATH")"
              - uses: tools/greet@v1
                with: { who-to greet: '%{{ inputs.name }}' }
              - id: deeper
                uses: ./deeper
          END
          cat > deeper/action.yaml <<'END'
          outputs:
            said: { value: deep }
          runs:
            using: composite
            steps:
              - uses: ./js
          END
          cat > js/action.yml <<'END'
          runs:
            using: node20
            pre: never.js
            main: main.js
            post: post.js
          END
          echo 'console.log("main of the local one")' > js/main.js
          echo 'console.log("post of the local one")' > js/post.js
      - id: outer
        uses: ./.forgejo/actions/outer
        with: { name: Forgejo }
      - run: echo "got ${{ steps.outer.outputs.said }}"
      - if: false
        uses: ./nowhere
"#;

fn assert_local_ran(report: &Report) {
    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    let log = report.log_of(1);
    for line in [
        "hi Forgejo in outer",
        "hello Forgejoundefined",
        "main of the local one",
    ] {
        assert!(log.iter().any(|l| l == line), "{line:?} is not in {log:?}");
    }
    assert_eq!(report.log_of(2), ["got deep"]);
    for line in ["Post ./js", "post of the local one", "Post tools/greet@v1"] {
        assert!(report.lines.iter().any(|l| l == line), "{:?}", report.lines);
    }
}

#[tokio::test]
async fn runs_actions_in_the_workspace() {
    let forge = Forge::start("local", true, Duration::ZERO).await;
    create_composite_actions(&forge);
    let job = format!("    runs-on: test{LOCAL_JOB}");

    let report = forge.run("local", &job, NO_ENGINE).await;

    assert_local_ran(&report);
}

#[tokio::test]
async fn runs_actions_in_the_workspace_of_a_container() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("local-boxed", true, Duration::ZERO).await;
    create_composite_actions(&forge);
    // The image has no `bash`, so the scripts of the actions must ask for none.
    let job = format!("    runs-on: boxed{LOCAL_JOB}");
    let report = forge.run("local-boxed", &job, (NODE_IMAGE, &socket)).await;

    assert_local_ran(&report);
}

#[tokio::test]
async fn tells_why_an_action_in_the_workspace_cannot_run() {
    let forge = Forge::start("local-broken", true, Duration::ZERO).await;
    let job = r#"    runs-on: test
    steps:
      - run: |
          mkdir broken self folder folder/action.yml
          echo 'runs: { using: go }' > broken/action.yml
          echo 'runs: { using: composite, steps: [{ uses: ./self }] }' > self/action.yml
      - uses: ./missing
        continue-on-error: true
      - uses: ./broken
        if: always()
        continue-on-error: true
      - uses: ./folder
        continue-on-error: true
      - uses: ./self
"#;

    let report = forge.run("local-broken", job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Failure);
    for line in [
        "Cannot use the action ./missing: there is no `action.yml`; was the repository checked out?.",
        "Cannot use the action ./broken: actions that run with \"go\" are not supported yet.",
        "Cannot use the action ./folder: not a file of at most 1 MiB.",
        "Cannot use the action ./self: actions are nested more than 10 deep.",
    ] {
        assert_logged(&report, line);
    }
}

/// Writes an action that shows that it ran.
const WRITE_LOCAL: &str = r#"
    steps:
      - run: |
          mkdir here
          echo 'runs: { using: composite, steps: [{ run: echo ran }] }' > here/action.yml
"#;

#[tokio::test]
async fn cleans_up_with_an_action_in_the_workspace_after_the_time_of_the_job() {
    let forge = Forge::start("local-late", false, Duration::ZERO).await;
    let job = format!(
        "    runs-on: test{WRITE_LOCAL}      - run: sleep 40
      - uses: ./here
        if: always()
"
    );

    let report = run_with(
        "local-late",
        &job,
        &forge.server.uri(),
        Duration::from_secs(2),
        NO_ENGINE,
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(report.log_of(2), ["ran"], "{:?}", report.lines);
}

#[tokio::test]
async fn skips_an_action_in_the_workspace_if_what_it_uses_fails_to_set_up() {
    let forge = Forge::start("local-pre", false, Duration::ZERO).await;
    let manifest = action("pre: fail.js, main: main.js");
    forge.repository(
        "tools/fragile",
        &[
            ("action.yml", &manifest),
            ("main.js", "console.log('main')"),
            ("fail.js", "process.exit(1)"),
        ],
    );
    let job = r"    runs-on: test
    steps:
      - run: |
          mkdir here
          echo 'runs: { using: composite, steps: [{ uses: tools/fragile@v1 }] }' > here/action.yml
      - uses: ./here
";

    let report = forge.run("local-pre", job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_eq!(report.steps()[1], TaskResult::Skipped, "{:?}", report.lines);
    assert_logged(&report, "Pre tools/fragile@v1");
}

/// The image of the Docker actions under test, which has no `bash` and no `node`.
const ACTION_IMAGE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

/// Pulls the image before a job, which a new machine would else spend some of its time on, and log
/// in its steps.
async fn pull_action_image(socket: &str) {
    let engine = Engine::new(socket.parse().unwrap());
    if engine.image(ACTION_IMAGE).await.unwrap().is_none() {
        engine.pull(ACTION_IMAGE, None, None, None).await.unwrap();
    }
}

/// A Docker action with a program for each phase.
fn docker_action(forge: &Forge) {
    let manifest = format!(
        r#"
inputs:
  who: {{ default: world }}
outputs: {{}}
runs:
  using: docker
  image: docker://{ACTION_IMAGE}
  pre-entrypoint: /bin/true
  entrypoint: /bin/sh
  args: [-c, 'echo "$GREETING $INPUT_WHO"; cat "$GITHUB_ACTION_PATH/data"; echo "said=${{{{ inputs.who }}}}" >> "$GITHUB_OUTPUT"']
  env: {{ GREETING: 'hello ${{{{ inputs.who }}}}' }}
  post-entrypoint: /bin/true
"#
    );
    forge.repository(
        "tools/boxed",
        &[("action.yml", &manifest), ("data", "of the action\n")],
    );
}

/// Steps in containers of images, which share the workspace with the other steps.
fn docker_job(label: &str) -> String {
    format!(
        r#"    runs-on: {label}
    env: {{ FROM_JOB: here }}
    steps:
      - run: echo from-a-step > file
      - uses: docker://{ACTION_IMAGE}
        id: image
        with:
          entrypoint: /bin/sh
          args: -c 'cat file; echo "$FROM_JOB $INPUT_ENTRYPOINT"; echo from-the-image > back; echo "n=1" >> "$GITHUB_OUTPUT"'
      - id: action
        uses: tools/boxed@v1
        with: {{ who: Forgejo }}
      - run: cat back; echo "${{{{ steps.image.outputs.n }}}} ${{{{ steps.action.outputs.said }}}}"
"#
    )
}

fn assert_docker_ran(report: &Report) {
    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.log_of(1), ["from-a-step", "here /bin/sh"]);
    assert_eq!(report.log_of(2), ["hello Forgejo Forgejo", "of the action"]);
    assert_eq!(report.log_of(3), ["from-the-image", "1 Forgejo"]);
    for line in ["Pre tools/boxed@v1", "Post tools/boxed@v1"] {
        assert!(report.lines.iter().any(|l| l == line), "{:?}", report.lines);
    }
}

/// Needs a container engine that sees the files of the tests.
#[tokio::test]
async fn runs_docker_actions_for_a_job_on_the_host() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("docker", true, Duration::ZERO).await;
    docker_action(&forge);
    pull_action_image(&socket).await;

    let report = forge
        .run("docker", &docker_job("test"), (ACTION_IMAGE, &socket))
        .await;

    assert_docker_ran(&report);
}

#[tokio::test]
async fn runs_docker_actions_for_a_job_in_a_container() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("docker-boxed", true, Duration::ZERO).await;
    docker_action(&forge);
    pull_action_image(&socket).await;

    let report = forge
        .run("docker-boxed", &docker_job("boxed"), (NODE_IMAGE, &socket))
        .await;

    assert_docker_ran(&report);
}

#[tokio::test]
async fn says_how_a_docker_action_failed() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("docker-broken", true, Duration::ZERO).await;
    let manifest = format!(
        "runs: {{ using: docker, image: 'docker://{ACTION_IMAGE}', args: ['${{{{ hashFiles() }}}}'] }}"
    );
    forge.repository("tools/unknown", &[("action.yml", &manifest)]);
    let job = format!(
        r#"    runs-on: test
    steps:
      - uses: docker://{ACTION_IMAGE}
        with: {{ args: sh -c "exit 3" }}
        continue-on-error: true
      - uses: docker://{ACTION_IMAGE}
        with: {{ args: "'open" }}
        continue-on-error: true
      - uses: docker://localhost:1/none:1
        continue-on-error: true
      - uses: tools/unknown@v1
        continue-on-error: true
      - uses: docker://{ACTION_IMAGE}
        with: {{ args: sleep 60 }}
        timeout-minutes: 0
"#
    );

    let report = forge
        .run("docker-broken", &job, (ACTION_IMAGE, &socket))
        .await;

    assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
    assert_eq!(report.steps(), [TaskResult::Failure; 5]);
    assert_logged(&report, "unclosed quote");
    assert_logged(&report, "wrong arguments for `hashFiles`");
    assert_logged(&report, "localhost:1/none:1");
    assert_logged(&report, "Timed out");
}

#[tokio::test]
async fn needs_an_engine_for_a_docker_action() {
    let forge = Forge::start("docker-none", true, Duration::ZERO).await;
    let job = format!("    runs-on: test\n    steps: [{{ uses: 'docker://{ACTION_IMAGE}' }}]\n");

    let report = forge.run("docker-none", &job, NO_ENGINE).await;

    assert_eq!(report.result(), TaskResult::Failure);
    assert_logged(&report, "cannot connect to the container engine at unix://");
}

#[tokio::test]
async fn ends_the_container_of_an_action_when_the_time_of_the_job_is_up() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("docker-long", true, Duration::ZERO).await;
    pull_action_image(&socket).await;
    let job = format!(
        r#"    runs-on: test
    steps:
      - uses: docker://{ACTION_IMAGE}
        with: {{ args: sh -c "echo started; exec sleep 60" }}
      - uses: docker://{ACTION_IMAGE}
        if: always()
        with: {{ args: echo cleaning }}
"#
    );

    let report = run_with(
        "docker-long",
        &job,
        &forge.server.uri(),
        Duration::from_secs(15),
        (ACTION_IMAGE, &socket),
    )
    .await;

    assert_eq!(report.result(), TaskResult::Failure, "{:?}", report.lines);
    assert_eq!(report.log_of(0)[0], "started");
    assert_eq!(report.log_of(1), ["cleaning"]);
}

#[tokio::test]
async fn cancels_docker_actions_and_still_cleans_up_with_them() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let job = format!(
        r"    runs-on: test
    steps:
      - uses: docker://{ACTION_IMAGE}
        with: {{ args: sleep 60 }}
      - uses: docker://{ACTION_IMAGE}
        if: always()
        with: {{ args: echo cleaning }}
"
    );
    pull_action_image(&socket).await;

    let report = run_task(
        "docker-cancel",
        &job,
        Duration::from_secs(60),
        TaskResult::Cancelled,
        Task::default(),
        (ACTION_IMAGE, &socket),
    )
    .await;

    assert_eq!(report.result(), TaskResult::Cancelled, "{:?}", report.lines);
    assert_eq!(report.log_of(1), ["cleaning"]);
}

/// An action whose image is built from its `Dockerfile`, with a file of the action in it.
fn built_action(forge: &Forge, name: &str, instruction: &str) {
    let manifest = r#"
inputs:
  who: { default: world }
runs:
  using: docker
  image: Dockerfile
  args: ['cat /data; echo "$INPUT_WHO"']
"#;
    let dockerfile = format!(
        "FROM {ACTION_IMAGE}\nCOPY data /data\n{instruction}\nENTRYPOINT [\"/bin/sh\", \"-c\"]\n"
    );
    forge.repository(
        name,
        &[
            ("action.yml", manifest),
            ("Dockerfile", &dockerfile),
            ("data", "built in\n"),
        ],
    );
}

async fn runs_a_built_action(name: &str, label: &str, image: &str) {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start(name, true, Duration::ZERO).await;
    built_action(&forge, "tools/built", "RUN echo building-it");
    let job = format!(
        "    runs-on: {label}\n    steps:\n      - uses: tools/built@v1\n        with: {{ who: Forgejo }}\n"
    );

    let report = forge.run(name, &job, (image, &socket)).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    let log = report.log_of(0);
    let expected = ["built in", "Forgejo"].map(str::to_owned);
    assert!(log.ends_with(&expected), "{log:?}");
}

#[tokio::test]
async fn builds_the_image_of_an_action_for_a_job_on_the_host() {
    runs_a_built_action("built", "test", ACTION_IMAGE).await;
}

#[tokio::test]
async fn builds_the_image_of_an_action_for_a_job_in_a_container() {
    runs_a_built_action("built-boxed", "boxed", NODE_IMAGE).await;
}

#[tokio::test]
async fn says_why_an_image_cannot_be_built() {
    let Ok(socket) = env::var("FORGEJO_RUNNER_TEST_ENGINE") else {
        return;
    };
    let forge = Forge::start("unbuilt", true, Duration::ZERO).await;
    built_action(&forge, "tools/failing", "RUN exit 7");
    built_action(&forge, "tools/slow", "RUN sleep 60");
    let manifest = "runs: { using: docker, image: missing/Dockerfile }";
    forge.repository("tools/empty", &[("action.yml", manifest)]);
    let job = r"    runs-on: test
    steps:
      - uses: tools/failing@v1
        continue-on-error: true
      - uses: tools/empty@v1
        continue-on-error: true
      - uses: tools/slow@v1
        timeout-minutes: 0
        continue-on-error: true
";

    let report = forge.run("unbuilt", job, (ACTION_IMAGE, &socket)).await;

    assert_eq!(report.result(), TaskResult::Success, "{:?}", report.lines);
    assert_eq!(report.steps(), [TaskResult::Failure; 3]);
    for text in ["cannot build the image", "missing/Dockerfile", "Timed out"] {
        assert_logged(&report, text);
    }
}
