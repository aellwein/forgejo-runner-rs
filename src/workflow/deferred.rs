// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings that may be written as an expression, which is evaluated when the setting is
//! needed.

use std::{fmt, time::Duration};

use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor, value::MapAccessDeserializer},
};
use serde_json::Value;

use super::{Env, WorkflowError, unsupported};
use crate::expression::{ExpressionError, Scope};

/// A value that is written out, or comes from an expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deferred<T> {
    Known(T),
    Expression(String),
}

fn is_expression(text: &str) -> bool {
    text.contains("${{")
}

fn minutes(text: &str) -> Option<Duration> {
    let minutes: u64 = text.parse().ok()?;
    Some(Duration::from_secs(minutes.saturating_mul(60)))
}

/// A `timeout-minutes`, which the server writes as a string.
pub(super) fn time_limit(
    written: Option<Value>,
) -> Result<Option<Deferred<Duration>>, WorkflowError> {
    let Some(written) = written else {
        return Ok(None);
    };
    let text = match written {
        Value::String(text) if is_expression(&text) => {
            return Ok(Some(Deferred::Expression(text)));
        }
        Value::String(text) => text,
        value => value.to_string(),
    };
    minutes(&text)
        .map(|limit| Some(Deferred::Known(limit)))
        .ok_or_else(|| unsupported(&format!("`timeout-minutes: {text}`")))
}

/// A `continue-on-error`.
pub(super) fn flag(written: Option<Value>) -> Result<Deferred<bool>, WorkflowError> {
    match written {
        None => Ok(Deferred::Known(false)),
        Some(Value::Bool(flag)) => Ok(Deferred::Known(flag)),
        Some(Value::String(text)) if is_expression(&text) => Ok(Deferred::Expression(text)),
        Some(Value::String(text)) if text == "true" || text == "false" => {
            Ok(Deferred::Known(text == "true"))
        }
        Some(other) => Err(unsupported(&format!("`continue-on-error: {other}`"))),
    }
}

impl Deferred<Duration> {
    /// The time limit. `None` if an expression comes to nothing.
    ///
    /// # Errors
    ///
    /// Fails if the expression cannot be evaluated or comes to no whole number of minutes.
    pub fn limit(&self, scope: &Scope<'_>) -> Result<Option<Duration>, ExpressionError> {
        match self {
            Self::Known(limit) => Ok(Some(*limit)),
            Self::Expression(template) => {
                let text = scope.interpolate(template)?;
                match text.trim() {
                    "" => Ok(None),
                    text => minutes(text)
                        .map(Some)
                        .ok_or_else(|| ExpressionError::Minutes(text.to_owned())),
                }
            }
        }
    }
}

impl Deferred<bool> {
    /// Whether it is set.
    ///
    /// # Errors
    ///
    /// Fails if the expression cannot be evaluated.
    pub fn is_set(&self, scope: &Scope<'_>) -> Result<bool, ExpressionError> {
        match self {
            Self::Known(flag) => Ok(*flag),
            Self::Expression(template) => scope.is_truthy(template),
        }
    }
}

/// An `env`: names with values that may hold expressions, or one expression for all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Variables {
    Map(Env),
    Expression(String),
}

impl Default for Variables {
    fn default() -> Self {
        Self::Map(Env::new())
    }
}

impl Variables {
    /// The variables with their expressions evaluated.
    ///
    /// # Errors
    ///
    /// Fails if an expression cannot be evaluated, or does not come to names with values.
    pub fn evaluate(&self, scope: &Scope<'_>) -> Result<Env, ExpressionError> {
        match self {
            Self::Map(values) => scope.interpolate_values(values),
            Self::Expression(template) => scope.variables(template),
        }
    }
}

/// Not `untagged`, which would forget how to read a number as text.
impl<'de> Deserialize<'de> for Variables {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Written)
    }
}

struct Written;

impl<'de> Visitor<'de> for Written {
    type Value = Variables;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("variables or an expression")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
        if is_expression(text) {
            Ok(Variables::Expression(text.to_owned()))
        } else {
            Err(E::custom("`env` must be variables or an expression"))
        }
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(Variables::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Env::deserialize(MapAccessDeserializer::new(map)).map(Variables::Map)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, json};

    use super::*;
    use crate::expression::Status;

    #[test]
    fn reads_variables_or_an_expression() {
        let read = |text: &str| serde_saphyr::from_str::<Variables>(text);

        let map = Variables::Map(Env::from([("A".to_owned(), "1".to_owned())]));
        assert_eq!(read("{ A: 1 }").unwrap(), map);
        assert_eq!(read("~").unwrap(), Variables::default());
        let expression = Variables::Expression("${{ vars.E }}".to_owned());
        assert_eq!(read("'${{ vars.E }}'").unwrap(), expression);
        for bad in ["text", "[a]", "1"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn evaluates_what_was_deferred() {
        let contexts = Map::from_iter([(
            "vars".to_owned(),
            json!({
                "T": "2", "E": "{\"A\": 1, \"B\": true, \"C\": null}", "N": "{\"A\": []}"
            }),
        )]);
        let scope = Scope {
            contexts: &contexts,
            status: Status::Success,
            hashes: None,
        };
        let limit = |text: &str| Deferred::<Duration>::Expression(text.to_owned()).limit(&scope);
        let env = |text: &str| Variables::Expression(text.to_owned()).evaluate(&scope);

        assert_eq!(limit("${{ vars.T }}"), Ok(Some(Duration::from_secs(120))));
        assert_eq!(limit("${{ vars.none }}"), Ok(None));
        assert_eq!(
            limit("${{ 'soon' }}"),
            Err(ExpressionError::Minutes("soon".to_owned()))
        );
        let expected = [("A", "1"), ("B", "true"), ("C", "")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(env(" ${{ fromJSON(vars.E) }} "), Ok(Env::from(expected)));
        for bad in [
            "${{ vars.T }}",
            "${{ fromJSON(vars.N) }}",
            "a ${{ vars.E }}",
            "${{ vars.E }} b",
        ] {
            assert!(env(bad).is_err(), "{bad}");
        }
        let set = Deferred::Expression("${{ vars.T == 2 }}".to_owned());
        assert_eq!(set.is_set(&scope), Ok(true));
    }

    #[test]
    fn reads_whether_to_continue() {
        for (written, expected) in [
            (None, false),
            (Some(json!(true)), true),
            (Some(json!("true")), true),
            (Some(json!("false")), false),
        ] {
            assert_eq!(flag(written).unwrap(), Deferred::Known(expected));
        }
        assert!(flag(Some(json!("yes"))).is_err());
    }
}
