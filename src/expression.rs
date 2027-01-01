// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The expression language of workflows: `${{ … }}` in values and the conditions of `if`.
//!
//! Values are those of JSON. Comparisons of different types compare as numbers, and strings
//! compare without regard to case.

mod evaluate;
mod functions;
mod lexer;
mod parser;
mod value;

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use thiserror::Error;

use self::{
    lexer::{Token, tokenize},
    parser::Parser,
    value::{to_text, truthy},
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ExpressionError {
    #[error("cannot read the expression: {0}")]
    Syntax(String),
    #[error("the context `{0}` is not available here")]
    Context(String),
    #[error("the function `{0}` is not supported yet")]
    Function(String),
    /// The hash of these patterns has to be taken before the expression can be evaluated.
    #[error("`hashFiles` is not available here")]
    Unhashed(Vec<String>),
    #[error("cannot hash the files: {0}")]
    Hashing(String),
    #[error("wrong arguments for `{0}`")]
    Arguments(String),
    #[error("`case` needs a true or false to decide by, not {0:?}")]
    Predicate(String),
    #[error("`timeout-minutes` needs a whole number of minutes, not {0:?}")]
    Minutes(String),
    #[error("`env` must come to names with plain values")]
    Variables,
    #[error("unclosed quote in {0:?}")]
    Quote(String),
}

/// What `success()`, `failure()` and `cancelled()` ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Success,
    Failure,
    Cancelled,
    /// Something needed was skipped: nothing failed, but it is no success either.
    Skipped,
}

/// The results of `hashFiles`, by its patterns.
pub type Hashes = BTreeMap<Vec<String>, String>;

/// What an expression can see. It holds secrets, so it has no `Debug`.
pub struct Scope<'a> {
    pub contexts: &'a Map<String, Value>,
    pub status: Status,
    /// What `hashFiles` comes to for the patterns that have been asked for. `None` where it
    /// cannot be used.
    pub hashes: Option<&'a Hashes>,
}

fn syntax(message: impl Into<String>) -> ExpressionError {
    ExpressionError::Syntax(message.into())
}

impl Scope<'_> {
    /// Replaces every `${{ … }}` in `template` by the text of its value.
    ///
    /// # Errors
    ///
    /// Fails if an expression cannot be read or evaluated.
    pub fn interpolate(&self, template: &str) -> Result<String, ExpressionError> {
        let mut out = String::new();
        let mut rest = template;
        while let Some((before, after)) = rest.split_once("${{") {
            out.push_str(before);
            let (tokens, after) = tokenize(after)?;
            rest = after.ok_or_else(|| syntax("`${{` is not closed"))?;
            out.push_str(&to_text(&self.evaluate(&Parser::parse(tokens)?)?));
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Replaces the expressions in every value of `values`.
    ///
    /// # Errors
    ///
    /// Fails if an expression cannot be read or evaluated.
    pub fn interpolate_values(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ExpressionError> {
        values
            .iter()
            .map(|(name, value)| Ok((name.clone(), self.interpolate(value)?)))
            .collect()
    }

    /// The value of `template`, which is one `${{ … }}` and nothing else.
    fn value(&self, template: &str) -> Result<Value, ExpressionError> {
        let wrong = || syntax("it must be one expression and nothing else");
        let inner = template.trim().strip_prefix("${{").ok_or_else(wrong)?;
        match tokenize(inner)? {
            (tokens, Some("")) => self.evaluate(&Parser::parse(tokens)?),
            _ => Err(wrong()),
        }
    }

    /// Whether the value of the expression `template` counts as true.
    ///
    /// # Errors
    ///
    /// Fails if it is no expression or cannot be evaluated.
    pub fn is_truthy(&self, template: &str) -> Result<bool, ExpressionError> {
        Ok(truthy(&self.value(template)?))
    }

    /// The names and values of the object that the expression `template` comes to.
    ///
    /// # Errors
    ///
    /// Fails if it cannot be evaluated or comes to something else.
    pub fn variables(&self, template: &str) -> Result<BTreeMap<String, String>, ExpressionError> {
        let Value::Object(object) = self.value(template)? else {
            return Err(ExpressionError::Variables);
        };
        object
            .into_iter()
            .map(|(name, value)| match value {
                Value::Array(_) | Value::Object(_) => Err(ExpressionError::Variables),
                value => Ok((name, to_text(&value))),
            })
            .collect()
    }

    /// Evaluates the condition of `if`. Without a status function it also asks for `success()`.
    ///
    /// # Errors
    ///
    /// Fails if the condition cannot be read or evaluated.
    pub fn condition(&self, condition: Option<&str>) -> Result<bool, ExpressionError> {
        let success = self.status == Status::Success;
        let condition = condition.unwrap_or_default().trim();
        let (tokens, rest) = match condition.strip_prefix("${{") {
            Some(inner) => {
                let (tokens, rest) = tokenize(inner)?;
                match rest {
                    Some("") => (tokens, None),
                    // As text such a condition would always be true, which nobody means.
                    _ => return Err(syntax("`if` mixes `${{ }}` with other text")),
                }
            }
            None => tokenize(condition)?,
        };
        if rest.is_some() {
            return Err(syntax("unexpected `}}`"));
        }
        if tokens.is_empty() {
            return Ok(success);
        }
        let asks_for_status = tokens.windows(2).any(|pair| {
            matches!(pair, [Token::Name(name), Token::Open] if
                ["success", "failure", "cancelled", "always"]
                    .iter()
                    .any(|function| name.eq_ignore_ascii_case(function)))
        });
        let value = truthy(&self.evaluate(&Parser::parse(tokens)?)?);
        Ok(value && (asks_for_status || success))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn contexts() -> Map<String, Value> {
        let Value::Object(contexts) = json!({
            "github": { "ref": "refs/heads/Main", "run_number": "7", "event": {
                "commits": [{ "id": "a" }, { "id": "b" }, {}],
            }},
            "env": { "EMPTY": "" },
        }) else {
            panic!("an object");
        };
        contexts
    }

    fn eval(expression: &str) -> Result<String, ExpressionError> {
        let contexts = contexts();
        let scope = Scope {
            contexts: &contexts,
            status: Status::Success,
            hashes: None,
        };
        scope.interpolate(&format!("${{{{ {expression} }}}}"))
    }

    #[test]
    fn evaluates_like_the_original() {
        for (expression, expected) in [
            ("null", ""),
            ("true", "true"),
            ("42", "42"),
            ("-9.5", "-9.5"),
            ("0xff", "255"),
            ("-2.99e-2", "-0.0299"),
            ("'it''s }}'", "it's }}"),
            ("1 == 1.0", "true"),
            ("'A' == 'a'", "true"),
            ("'1' == 1", "true"),
            ("'' == 0", "true"),
            ("null == 0", "true"),
            ("null == false", "true"),
            ("'x' == 0", "false"),
            ("'x' != 0", "true"),
            ("'x' < 1", "false"),
            ("2 > 1", "true"),
            ("'b' >= 'a'", "true"),
            ("!''", "true"),
            ("!github", "false"),
            ("'' || 'b'", "b"),
            ("'a' && 'b'", "b"),
            ("0 && 'b'", "0"),
            ("1 == 2 || 2 == 2 && !false", "true"),
            ("(1 == 2 || 2 == 2) && false", "false"),
            ("GitHub.REF", "refs/heads/Main"),
            ("github['ref']", "refs/heads/Main"),
            ("github.nothing.at.all", ""),
            ("github.event.commits[1].id", "b"),
            ("join(github.event.commits.*.id)", "a,b"),
            ("join(github.event.commits[*].id, ' ')", "a b"),
            ("contains(github.event.commits.*.id, 'B')", "true"),
            ("contains('Hello', 'ell')", "true"),
            ("startsWith(github.ref, 'REFS/heads/')", "true"),
            ("endsWith(github.ref, '/main')", "true"),
            ("format('{0}-{1} {{}}', github.run_number, 2)", "7-2 {}"),
            ("fromJSON('{\"a\":[1,2]}').a[1]", "2"),
            ("toJSON(env)", "{\n  \"EMPTY\": \"\"\n}"),
            ("github.event", "Object"),
            ("github.event == 1", "false"),
            ("github.event != github.event", "true"),
            ("env < 1", "false"),
            ("null == null", "true"),
            ("2 <= 2", "true"),
            ("github.event.commits", "Array"),
            ("!null", "true"),
            ("join('one')", "one"),
            ("join(env.*, '+')", ""),
            ("join(github.run_number.*)", ""),
            ("case(true, 'a', 'b')", "a"),
            ("case(false, 'a', 'b')", "b"),
            ("case(1 == 2, 'a', 2 == 2, 'b', 'c')", "b"),
            ("CASE(false, 'a', false, 'b', 'c')", "c"),
            // The value keeps its type.
            ("case(true, false, true) || 'no'", "no"),
            ("case(true, github.event, null).commits[0].id", "a"),
            // What is not chosen is not evaluated.
            (
                "case(true, 'a', matrix.os, fromJSON('{'), hashFiles('x'))",
                "a",
            ),
            ("case(false, fromJSON('{'), 'b')", "b"),
            (
                "success() && !failure() && !cancelled() && always()",
                "true",
            ),
        ] {
            assert_eq!(eval(expression).as_deref(), Ok(expected), "{expression}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_evaluate() {
        for expression in [
            "",
            "1 +",
            "'open",
            "a b",
            "(1",
            "f(1 2)",
            "github.",
            "github[1",
            "#",
            "1x",
            "format('{1}', 1)",
            "format('{', 1)",
            "fromJSON('{')",
            "contains(1)",
            "case()",
            "case(true, 'a')",
            "case(false, 'a', true, 'b')",
        ] {
            assert!(eval(expression).is_err(), "{expression}");
        }
        assert_eq!(
            eval("matrix.os"),
            Err(ExpressionError::Context("matrix".to_owned()))
        );
        assert_eq!(
            eval("hashFiles('a')"),
            Err(ExpressionError::Unhashed(vec!["a".to_owned()]))
        );
        assert_eq!(
            eval("hashFiles()"),
            Err(ExpressionError::Arguments("hashFiles".to_owned()))
        );
        for (expression, predicate) in [
            ("case('true', 'a', 'b')", "true"),
            ("case(false, 'a', 1, 'b', 'c')", "1"),
        ] {
            let refused = Err(ExpressionError::Predicate(predicate.to_owned()));
            assert_eq!(eval(expression), refused, "{expression}");
        }
        assert_eq!(
            eval("toYaml('a')"),
            Err(ExpressionError::Function("toYaml".to_owned()))
        );
        let deep = "!".repeat(10_000);
        assert!(eval(&format!("{deep}true")).is_err());
    }

    #[test]
    fn keeps_the_text_around_expressions() {
        let contexts = contexts();
        let scope = Scope {
            contexts: &contexts,
            status: Status::Success,
            hashes: None,
        };
        assert_eq!(
            scope.interpolate("a ${{ 1 }} b ${{'2'}}}} c"),
            Ok("a 1 b 2}} c".to_owned())
        );
        assert!(scope.interpolate("${{ 1").is_err());
    }

    #[test]
    fn asks_for_success_unless_a_condition_asks_about_the_status() {
        let contexts = contexts();
        let at = |status| Scope {
            contexts: &contexts,
            status,
            hashes: None,
        };
        for (condition, succeeding, failed) in [
            (None, true, false),
            (Some("true"), true, false),
            (Some("${{ github.run_number == 7 }}"), true, false),
            (Some("false"), false, false),
            (Some("always()"), true, true),
            (Some("failure()"), false, true),
            (Some("${{ !cancelled() }}"), true, true),
        ] {
            assert_eq!(at(Status::Success).condition(condition), Ok(succeeding));
            assert_eq!(at(Status::Failure).condition(condition), Ok(failed));
        }
        let scope = at(Status::Success);
        assert!(scope.condition(Some("${{ false }} && true")).is_err());
        assert!(scope.condition(Some("true }}")).is_err());
    }
}
