// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A job of a reusable workflow. Forgejo splits such a workflow into jobs of their own, and hands
//! the values that the caller passed to them down as the defaults of `on.workflow_call.inputs`.

use serde_json::{Map, Value};

/// The `inputs` of a called workflow, as far as `on` gives them a value.
pub(super) fn inputs(on: &Value) -> Map<String, Value> {
    let declared = on
        .get("workflow_call")
        .and_then(|call| call.get("inputs"))
        .and_then(Value::as_object);
    declared
        .into_iter()
        .flatten()
        .filter_map(|(name, input)| {
            let value = input.get("default")?;
            let boolean = input.get("type").and_then(Value::as_str) == Some("boolean");
            let value = if boolean {
                Value::Bool(value == true || value == "true")
            } else {
                value.clone()
            };
            Some((name.clone(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn takes_the_values_from_the_defaults() {
        let on = json!({ "workflow_call": { "inputs": {
            "text": { "type": "string", "default": "a" },
            "number": { "type": "number", "default": 7 },
            "yes": { "type": "boolean", "default": "true" },
            "no": { "type": "boolean", "default": false },
            "open": { "type": "string" },
        } } });

        let expected = json!({ "text": "a", "number": 7, "yes": true, "no": false });
        assert_eq!(Value::Object(inputs(&on)), expected);
    }

    #[test]
    fn has_none_for_other_triggers() {
        for on in [
            json!("push"),
            json!(["push"]),
            json!({ "workflow_call": null }),
        ] {
            assert!(inputs(&on).is_empty(), "{on}");
        }
    }
}
