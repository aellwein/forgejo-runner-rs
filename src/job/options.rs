// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `options` of a service, written as for `docker create`. Only those of its health check are
//! known, as the others can do anything with the machine of the engine.

use std::time::Duration;

use thiserror::Error;

use crate::engine::Health;

#[derive(Debug, Error, PartialEq, Eq)]
pub(super) enum OptionsError {
    #[error("the options have an unclosed quote")]
    Quote,
    #[error("the option {0:?} of a service is not supported yet")]
    Unknown(String),
    #[error("the option {0:?} of a service needs another value")]
    Value(String),
}

/// A duration such as `1m30s` or `500ms`.
fn duration(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut total = Duration::ZERO;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let number: u64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let letters = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let part = match &rest[..letters] {
            "ms" => Duration::from_millis(number),
            "s" => Duration::from_secs(number),
            "m" => Duration::from_secs(number.checked_mul(60)?),
            "h" => Duration::from_secs(number.checked_mul(3600)?),
            _ => return None,
        };
        total = total.checked_add(part)?;
        rest = &rest[letters..];
    }
    (!text.is_empty()).then_some(total)
}

/// The health check that `options` ask for.
pub(super) fn health(options: &str) -> Result<Option<Health>, OptionsError> {
    let words = shlex::split(options).ok_or(OptionsError::Quote)?;
    let mut words = words.into_iter();
    let mut health = Health::default();
    while let Some(word) = words.next() {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (word, None),
        };
        let known = matches!(
            name.as_str(),
            "--health-cmd"
                | "--health-interval"
                | "--health-timeout"
                | "--health-retries"
                | "--health-start-period"
        );
        if !known {
            return Err(OptionsError::Unknown(name));
        }
        let Some(value) = value.or_else(|| words.next()) else {
            return Err(OptionsError::Value(name));
        };
        let wrong = || OptionsError::Value(name.clone());
        match name.as_str() {
            "--health-cmd" => health.command = Some(value),
            "--health-retries" => health.retries = Some(value.parse().map_err(|_| wrong())?),
            "--health-interval" => health.interval = Some(duration(&value).ok_or_else(wrong)?),
            "--health-timeout" => health.timeout = Some(duration(&value).ok_or_else(wrong)?),
            _ => health.start_period = Some(duration(&value).ok_or_else(wrong)?),
        }
    }
    Ok((health != Health::default()).then_some(health))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_options_of_a_health_check() {
        let read = health(
            "--health-cmd 'pg_isready -U a' --health-interval=1m30s --health-timeout 500ms \
             --health-retries 20 --health-start-period 1h",
        )
        .unwrap()
        .unwrap();
        assert_eq!(read.command.as_deref(), Some("pg_isready -U a"));
        assert_eq!(read.interval, Some(Duration::from_secs(90)));
        assert_eq!(read.timeout, Some(Duration::from_millis(500)));
        assert_eq!(read.retries, Some(20));
        assert_eq!(read.start_period, Some(Duration::from_secs(3600)));
        assert_eq!(health(""), Ok(None));
    }

    #[test]
    fn refuses_other_options_and_values() {
        let unknown = health("--privileged");
        assert_eq!(
            unknown,
            Err(OptionsError::Unknown("--privileged".to_owned()))
        );
        assert_eq!(health("--health-cmd 'a"), Err(OptionsError::Quote));
        for wrong in [
            "--health-cmd",
            "--health-retries many",
            "--health-interval 10",
            "--health-timeout s",
            "--health-interval 1d",
            "--health-start-period=",
        ] {
            assert!(
                matches!(health(wrong), Err(OptionsError::Value(_))),
                "{wrong}"
            );
        }
    }
}
