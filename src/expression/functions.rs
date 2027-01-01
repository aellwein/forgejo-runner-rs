// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The functions that expressions can call.

use serde_json::Value;

use super::{
    ExpressionError, Status,
    value::{equal, to_text},
};

/// `{0}` stands for the first value, and two braces for one. `None` if the template is wrong.
fn format(template: &str, values: &[Value]) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let brace = &rest[at..=at];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        if brace == "}" {
            return None;
        }
        let (index, after) = rest.split_once('}')?;
        out.push_str(&to_text(values.get(index.parse::<usize>().ok()?)?));
        rest = after;
    }
    out.push_str(rest);
    Some(out)
}

fn join(list: &Value, separator: &str) -> String {
    match list {
        Value::Array(array) => array
            .iter()
            .map(to_text)
            .collect::<Vec<_>>()
            .join(separator),
        value => to_text(value),
    }
}

pub(super) fn call(
    status: Status,
    name: &str,
    arguments: &[Value],
) -> Result<Value, ExpressionError> {
    let wrong = || ExpressionError::Arguments(name.to_owned());
    let lower = |value: &Value| to_text(value).to_lowercase();
    Ok(match (name.to_ascii_lowercase().as_str(), arguments) {
        ("success", []) => Value::Bool(status == Status::Success),
        ("failure", []) => Value::Bool(status == Status::Failure),
        ("cancelled", []) => Value::Bool(status == Status::Cancelled),
        ("always", []) => Value::Bool(true),
        ("contains", [Value::Array(array), item]) => {
            Value::Bool(array.iter().any(|element| equal(element, item)))
        }
        ("contains", [search, item]) => Value::Bool(lower(search).contains(&lower(item))),
        ("startswith", [search, start]) => Value::Bool(lower(search).starts_with(&lower(start))),
        ("endswith", [search, end]) => Value::Bool(lower(search).ends_with(&lower(end))),
        ("format", [template, values @ ..]) => {
            Value::String(format(&to_text(template), values).ok_or_else(wrong)?)
        }
        ("join", [list]) => Value::String(join(list, ",")),
        ("join", [list, separator]) => Value::String(join(list, &to_text(separator))),
        ("tojson", [value]) => {
            Value::String(serde_json::to_string_pretty(value).map_err(|_| wrong())?)
        }
        ("fromjson", [text]) => serde_json::from_str(&to_text(text)).map_err(|_| wrong())?,
        (
            "success" | "failure" | "cancelled" | "always" | "contains" | "startswith" | "endswith"
            | "format" | "join" | "tojson" | "fromjson",
            _,
        ) => return Err(wrong()),
        _ => return Err(ExpressionError::Function(name.to_owned())),
    })
}
