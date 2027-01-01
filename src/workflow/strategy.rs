// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `strategy` of a job. The server makes one task of each combination of a matrix, and leaves
//! in it a matrix with that combination alone.

use std::{collections::BTreeMap, str::FromStr};

use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value, json};

use super::{WorkflowError, refuse_keys, unsupported};

/// How many jobs of a matrix run at once, if the workflow does not say.
const MAX_PARALLEL: u64 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strategy {
    /// The combination of this job. Empty without a matrix.
    pub matrix: Map<String, Value>,
    pub fail_fast: bool,
    pub max_parallel: u64,
}

impl Strategy {
    /// The contexts that expressions see it in.
    #[must_use]
    pub fn contexts(&self) -> [(String, Value); 2] {
        let strategy = json!({ "fail-fast": self.fail_fast, "max-parallel": self.max_parallel });
        [
            ("matrix".to_owned(), Value::Object(self.matrix.clone())),
            ("strategy".to_owned(), strategy),
        ]
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub(super) struct RawStrategy {
    matrix: Option<Value>,
    fail_fast: Option<Value>,
    max_parallel: Option<Value>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

/// A value that may also be written as a string.
pub(super) fn read<T: FromStr>(
    value: Option<Value>,
    or: T,
    what: &str,
) -> Result<T, WorkflowError> {
    value.map_or(Ok(or), |value| parse(value, what))
}

/// Like [`read`], for a value that is there.
pub(super) fn parse<T: FromStr>(value: Value, what: &str) -> Result<T, WorkflowError> {
    let text = match value {
        Value::String(text) => text,
        value => value.to_string(),
    };
    text.parse()
        .map_err(|_| unsupported(&format!("`{what}: {text}`")))
}

impl RawStrategy {
    pub(super) fn read(self) -> Result<Strategy, WorkflowError> {
        refuse_keys("strategy", &self.other)?;
        let unexpanded = || unsupported("a matrix that the server did not expand");
        let matrix = match self.matrix {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(matrix)) => matrix
                .into_iter()
                .map(|(name, values)| match values {
                    Value::Array(mut values) if values.len() == 1 => Ok((name, values.remove(0))),
                    _ => Err(unexpanded()),
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(unexpanded()),
        };
        Ok(Strategy {
            matrix,
            fail_fast: read(self.fail_fast, true, "fail-fast")?,
            max_parallel: read(self.max_parallel, MAX_PARALLEL, "max-parallel")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(strategy: &str) -> Result<Strategy, WorkflowError> {
        let raw: RawStrategy = serde_saphyr::from_str(strategy).unwrap();
        raw.read()
    }

    #[test]
    fn reads_the_combination_of_the_job() {
        let strategy = parse(
            "{ matrix: { os: [linux], n: [2], of: [{ a: true }] }, fail-fast: 'false', \
             max-parallel: 2 }",
        )
        .unwrap();
        assert_eq!(
            Value::Object(strategy.matrix.clone()),
            json!({ "os": "linux", "n": 2, "of": { "a": true } })
        );
        let [_, (_, seen)] = strategy.contexts();
        assert_eq!(seen, json!({ "fail-fast": false, "max-parallel": 2 }));
    }

    #[test]
    fn has_no_matrix_and_the_usual_settings_by_default() {
        for strategy in ["{}", "{ matrix: null }"] {
            let strategy = parse(strategy).unwrap();
            assert!(strategy.matrix.is_empty());
            assert!(strategy.fail_fast);
            assert_eq!(strategy.max_parallel, 4);
        }
    }

    #[test]
    fn refuses_what_the_server_should_have_done() {
        for strategy in [
            "{ matrix: { os: [a, b] } }",
            "{ matrix: { os: a } }",
            "{ matrix: '${{ fromJSON(needs.a.outputs.m) }}' }",
            "{ fail-fast: maybe }",
            "{ max-parallel: -1 }",
            "{ other: 1 }",
        ] {
            assert!(parse(strategy).is_err(), "{strategy}");
        }
    }
}
