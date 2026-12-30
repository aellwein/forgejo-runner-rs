// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The contexts of a task, which expressions read, and the variables made from them.

use std::env::consts::ARCH;

use prost_types::value::Kind;
use serde_json::{Map, Value, json};

use crate::{
    config::ServerUrl,
    proto::runner::{Result as TaskResult, Task},
    workflow::Env,
};

fn convert(value: &prost_types::Value) -> Value {
    match &value.kind {
        None | Some(Kind::NullValue(_)) => Value::Null,
        Some(Kind::BoolValue(value)) => (*value).into(),
        // Whole numbers keep no decimal point, for `toJSON`.
        Some(Kind::NumberValue(number)) => number
            .to_string()
            .parse()
            .map_or(Value::Null, Value::Number),
        Some(Kind::StringValue(value)) => value.clone().into(),
        Some(Kind::ListValue(list)) => list.values.iter().map(convert).collect(),
        Some(Kind::StructValue(object)) => convert_struct(object).into(),
    }
}

fn convert_struct(object: &prost_types::Struct) -> Map<String, Value> {
    object
        .fields
        .iter()
        .map(|(name, value)| (name.clone(), convert(value)))
        .collect()
}

/// The `github` context of the task, without what only the runner knows.
#[must_use]
pub fn github(task: &Task) -> Map<String, Value> {
    task.context
        .as_ref()
        .map(convert_struct)
        .unwrap_or_default()
}

/// Every token of the context, and every secret.
pub fn secrets_of<'a>(
    task: &'a Task,
    github: &'a Map<String, Value>,
) -> impl Iterator<Item = &'a str> {
    let tokens = github
        .iter()
        .filter(|(name, _)| name.ends_with("token"))
        .filter_map(|(_, value)| value.as_str());
    task.secrets.values().map(String::as_str).chain(tokens)
}

/// The architecture as `runner.arch` names it, from the name that Rust has for it.
fn runner_arch(arch: &str) -> &'static str {
    match arch {
        "x86" => "X86",
        "x86_64" => "X64",
        "arm" => "ARM",
        "aarch64" => "ARM64",
        // GitHub has no name for the others.
        _ => "undefined",
    }
}

/// The contexts that do not change during the job.
#[must_use]
pub fn of_task(task: &Task, github: &Map<String, Value>) -> Map<String, Value> {
    let mut secrets: Map<String, Value> = task
        .secrets
        .iter()
        .map(|(name, value)| (name.clone(), value.clone().into()))
        .collect();
    if let Some(token) = github.get("token") {
        for name in ["GITHUB_TOKEN", "FORGEJO_TOKEN"] {
            secrets.entry(name).or_insert_with(|| token.clone());
        }
    }
    let needs: Map<String, Value> = task
        .needs
        .iter()
        .map(|(job, need)| {
            let result = match need.result() {
                TaskResult::Success => "success",
                TaskResult::Failure => "failure",
                TaskResult::Cancelled => "cancelled",
                TaskResult::Skipped | TaskResult::Unspecified => "skipped",
            };
            (
                job.clone(),
                json!({ "result": result, "outputs": need.outputs }),
            )
        })
        .collect();
    let inputs = github
        .get("event")
        .and_then(|event| event.get("inputs"))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let arch = runner_arch(ARCH);
    let mut contexts = Map::new();
    for (name, value) in [
        ("github", Value::Object(github.clone())),
        ("forgejo", Value::Object(github.clone())),
        ("secrets", Value::Object(secrets)),
        ("vars", json!(task.vars)),
        ("needs", Value::Object(needs)),
        ("inputs", inputs),
        ("runner", json!({ "os": "Linux", "arch": arch })),
    ] {
        contexts.insert(name.to_owned(), value);
    }
    contexts
}

/// The variables that every step starts with.
#[must_use]
pub fn default_env(github: &Map<String, Value>) -> Env {
    let mut env = Env::new();
    for name in ["CI", "FORGEJO_ACTIONS", "GITHUB_ACTIONS"] {
        env.insert(name.to_owned(), "true".to_owned());
    }
    for name in [
        "action_repository",
        "actor",
        "api_url",
        "base_ref",
        "event_name",
        "head_ref",
        "job",
        "ref",
        "ref_name",
        "ref_type",
        "repository",
        "repository_owner",
        "retention_days",
        "run_attempt",
        "run_id",
        "run_number",
        "server_url",
        "sha",
        "workflow",
    ] {
        if let Some(Value::String(value)) = github.get(name) {
            env.insert(format!("GITHUB_{}", name.to_uppercase()), value.clone());
        }
    }
    env
}

/// What actions need to reach the services of the instance at `server`, such as the storage of
/// artifacts. The tokens are those of the job.
#[must_use]
pub fn service_env(github: &Map<String, Value>, server: &ServerUrl) -> Env {
    // Forgejo still names some of these as Gitea did.
    let text = |name: &str| {
        ["forgejo", "gitea"]
            .into_iter()
            .find_map(|prefix| github.get(&format!("{prefix}_{name}"))?.as_str())
            .filter(|value| !value.is_empty())
    };
    let server = server.join("");
    let server = server.trim_end_matches('/');
    let mut env = Env::new();
    for (name, value) in [
        ("ACTIONS_RESULTS_URL", Some(server.to_owned())),
        (
            "ACTIONS_RUNTIME_URL",
            Some(format!("{server}/api/actions_pipeline/")),
        ),
        (
            "ACTIONS_RUNTIME_TOKEN",
            text("runtime_token").map(str::to_owned),
        ),
        (
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            text("actions_id_token_request_url").map(str::to_owned),
        ),
        (
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
            text("actions_id_token_request_token").map(str::to_owned),
        ),
        (
            "FORGEJO_ACTIONS_RUNNER_VERSION",
            Some(env!("CARGO_PKG_VERSION").to_owned()),
        ),
    ] {
        if let Some(value) = value {
            env.insert(name.to_owned(), value);
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use prost_types::{ListValue, Struct};

    use super::*;
    use crate::proto::runner::TaskNeed;

    fn value(kind: Kind) -> prost_types::Value {
        prost_types::Value { kind: Some(kind) }
    }

    fn object(fields: impl IntoIterator<Item = (&'static str, Kind)>) -> Struct {
        Struct {
            fields: fields
                .into_iter()
                .map(|(name, kind)| (name.to_owned(), value(kind)))
                .collect(),
        }
    }

    #[test]
    fn architectures_have_the_names_of_github() {
        let names = ["x86", "x86_64", "arm", "aarch64", "riscv64"].map(runner_arch);
        assert_eq!(names, ["X86", "X64", "ARM", "ARM64", "undefined"]);
    }

    #[test]
    fn names_the_services_of_the_instance() {
        let github = json!({
            "forgejo_runtime_token": "new",
            "gitea_runtime_token": "old",
            "gitea_actions_id_token_request_token": "old-id",
            "forgejo_actions_id_token_request_url": "",
        });
        let server = "https://forgejo.example.org/git/".parse().unwrap();

        let env = service_env(github.as_object().unwrap(), &server);

        let expected = [
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "old-id"),
            ("ACTIONS_RESULTS_URL", "https://forgejo.example.org/git"),
            ("ACTIONS_RUNTIME_TOKEN", "new"),
            (
                "ACTIONS_RUNTIME_URL",
                "https://forgejo.example.org/git/api/actions_pipeline/",
            ),
            ("FORGEJO_ACTIONS_RUNNER_VERSION", env!("CARGO_PKG_VERSION")),
        ];
        assert_eq!(
            env,
            expected
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into()
        );
    }

    #[test]
    fn turns_the_context_of_a_task_into_json() {
        let inputs = object([("name", Kind::StringValue("x".to_owned()))]);
        let event = object([
            ("inputs", Kind::StructValue(inputs)),
            ("number", Kind::NumberValue(7.0)),
            ("draft", Kind::BoolValue(false)),
            ("nothing", Kind::NullValue(0)),
            (
                "list",
                Kind::ListValue(ListValue {
                    values: vec![value(Kind::NumberValue(1.5))],
                }),
            ),
        ]);
        let need = |result: TaskResult| TaskNeed {
            result: result.into(),
            ..TaskNeed::default()
        };
        let task = Task {
            context: Some(object([("event", Kind::StructValue(event))])),
            needs: [
                ("a", TaskResult::Failure),
                ("b", TaskResult::Cancelled),
                ("c", TaskResult::Skipped),
            ]
            .into_iter()
            .map(|(job, result)| (job.to_owned(), need(result)))
            .collect(),
            ..Task::default()
        };

        let contexts = of_task(&task, &github(&task));

        assert_eq!(contexts["inputs"], json!({ "name": "x" }));
        assert_eq!(
            contexts["github"]["event"].to_string(),
            r#"{"draft":false,"inputs":{"name":"x"},"list":[1.5],"nothing":null,"number":7}"#
        );
        let results: BTreeMap<_, _> = ["a", "b", "c"]
            .map(|job| (job, contexts["needs"][job]["result"].as_str()))
            .into();
        assert_eq!(
            results,
            BTreeMap::from([
                ("a", Some("failure")),
                ("b", Some("cancelled")),
                ("c", Some("skipped")),
            ])
        );
    }
}
