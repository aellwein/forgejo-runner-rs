// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! How a container tells whether what runs in it is ready. The engine need not run the check, so
//! it can be asked what it is, and it is run like any other command.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};

/// A check as a container is created with it. What is `None` stays as the image says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// A command for the shell of the container.
    pub command: Option<String>,
    pub interval: Option<Duration>,
    pub timeout: Option<Duration>,
    pub retries: Option<u32>,
    pub start_period: Option<Duration>,
    /// Takes away the check of the image.
    pub disabled: bool,
}

fn nanoseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

impl Health {
    /// As the engine reads it.
    pub(super) fn body(&self) -> Value {
        if self.disabled {
            return json!({ "Test": ["NONE"] });
        }
        let mut body = Map::new();
        if let Some(command) = &self.command {
            body.insert("Test".to_owned(), json!(["CMD-SHELL", command]));
        }
        for (name, duration) in [
            ("Interval", self.interval),
            ("Timeout", self.timeout),
            ("StartPeriod", self.start_period),
        ] {
            if let Some(duration) = duration {
                body.insert(name.to_owned(), nanoseconds(duration).into());
            }
        }
        if let Some(retries) = self.retries {
            body.insert("Retries".to_owned(), retries.into());
        }
        body.into()
    }
}

/// The check of a container that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The program and its arguments.
    pub command: Vec<String>,
    /// How long one run may take.
    pub timeout: Duration,
    /// How long it may fail until what runs in the container is taken to be broken.
    pub patience: Duration,
}

/// The check as the engine tells of it.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Told {
    test: Option<Vec<String>>,
    interval: Option<u64>,
    timeout: Option<u64>,
    retries: Option<u32>,
    start_period: Option<u64>,
}

impl Told {
    /// `None` if the container has no check.
    pub(super) fn check(self) -> Option<Check> {
        let test = self.test?;
        let (kind, rest) = test.split_first()?;
        let command = match (kind.as_str(), rest) {
            ("CMD", [_, ..]) => rest.to_vec(),
            ("CMD-SHELL", [line]) => ["/bin/sh", "-c", line].map(str::to_owned).into(),
            _ => return None,
        };
        // As Docker does where nothing is said.
        let duration = |told: Option<u64>, or: u64| match told {
            None | Some(0) => Duration::from_secs(or),
            Some(nanoseconds) => Duration::from_nanos(nanoseconds),
        };
        let retries = self.retries.filter(|&retries| retries > 0).unwrap_or(3);
        let interval = duration(self.interval, 30);
        let start = Duration::from_nanos(self.start_period.unwrap_or_default());
        Some(Check {
            command,
            timeout: duration(self.timeout, 30),
            patience: start.saturating_add(interval.saturating_mul(retries)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(told: &str) -> Option<Check> {
        serde_json::from_str::<Told>(told).unwrap().check()
    }

    #[test]
    fn says_only_what_is_set() {
        assert_eq!(Health::default().body(), json!({}));
        let second = Some(Duration::from_secs(1));
        let health = Health {
            command: Some("true".to_owned()),
            interval: second,
            timeout: second,
            retries: Some(2),
            start_period: second,
            disabled: false,
        };
        let disabled = Health {
            disabled: true,
            ..health.clone()
        };
        assert_eq!(disabled.body(), json!({ "Test": ["NONE"] }));
        assert_eq!(
            health.body(),
            json!({
                "Test": ["CMD-SHELL", "true"],
                "Interval": 1_000_000_000,
                "Timeout": 1_000_000_000,
                "StartPeriod": 1_000_000_000,
                "Retries": 2,
            })
        );
    }

    #[test]
    fn reads_the_check_of_a_container() {
        let shell = check(r#"{ "Test": ["CMD-SHELL", "ready"] }"#).unwrap();
        assert_eq!(shell.command, ["/bin/sh", "-c", "ready"]);
        assert_eq!(shell.timeout, Duration::from_secs(30));
        assert_eq!(shell.patience, Duration::from_secs(90));
        let direct = check(
            r#"{ "Test": ["CMD", "a", "b"], "Interval": 2000000000, "Retries": 5,
                 "StartPeriod": 1000000000 }"#,
        )
        .unwrap();
        assert_eq!(direct.command, ["a", "b"]);
        assert_eq!(direct.patience, Duration::from_secs(11));
        for none in ["{}", r#"{ "Test": [] }"#, r#"{ "Test": ["NONE"] }"#] {
            assert_eq!(check(none), None, "{none}");
        }
    }
}
