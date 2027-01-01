// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The values of expressions: how they convert, compare and hold each other.

use std::cmp::Ordering;

use serde_json::{Number, Value};

pub(super) fn number_value(number: f64) -> Value {
    // Not a number and the infinities have no place in JSON.
    Number::from_f64(number).map_or(Value::Null, Value::Number)
}

pub(super) fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x") {
        return u32::from_str_radix(hex, 16).ok().map(f64::from);
    }
    text.parse().ok().filter(|number: &f64| number.is_finite())
}

pub(super) fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(value) => f64::from(u8::from(*value)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) if text.trim().is_empty() => 0.0,
        Value::String(text) => parse_number(text).unwrap_or(f64::NAN),
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// The text a value has in a string.
pub(super) fn to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        // Whole numbers have no decimal point.
        Value::Number(number) => number.as_f64().map_or_else(String::new, |n| n.to_string()),
        Value::String(text) => text.clone(),
        Value::Array(_) => "Array".to_owned(),
        Value::Object(_) => "Object".to_owned(),
    }
}

pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// How two values compare, if they can be compared at all.
pub(super) fn order(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::String(left), Value::String(right)) => {
            Some(left.to_lowercase().cmp(&right.to_lowercase()))
        }
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => None,
        _ => to_number(left).partial_cmp(&to_number(right)),
    }
}

pub(super) fn equal(left: &Value, right: &Value) -> bool {
    order(left, right) == Some(Ordering::Equal)
}

/// The property `name` of an object, whose case does not matter, or an element of an array.
pub(super) fn member<'a>(value: &'a Value, name: &Value) -> Option<&'a Value> {
    match value {
        Value::Object(object) => {
            let name = to_text(name);
            object.get(&name).or_else(|| {
                object
                    .iter()
                    .find_map(|(key, value)| key.eq_ignore_ascii_case(&name).then_some(value))
            })
        }
        Value::Array(array) => {
            let index = to_number(name);
            // Only whole indexes exist, which the text of the number shows.
            array.get(index.to_string().parse::<usize>().ok()?)
        }
        _ => None,
    }
}
