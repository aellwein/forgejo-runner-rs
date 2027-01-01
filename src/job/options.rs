// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `options` of a container, written as for `docker create`. As Forgejo Runner does, only some
//! of them are taken from a workflow, and the others are ignored.

use std::{iter::Peekable, time::Duration, vec::IntoIter};

use thiserror::Error;

use crate::engine::{Extras, Health};

#[derive(Debug, Error, PartialEq, Eq)]
pub(super) enum OptionsError {
    #[error("the options have an unclosed quote")]
    Quote,
    #[error("the option {0:?} needs another value")]
    Value(String),
}

/// What `options` ask for. `extras.volumes` are not yet checked.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) health: Option<Health>,
    pub(super) extras: Extras,
    /// The names of the options that are not taken.
    pub(super) ignored: Vec<String>,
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

/// A number above zero, which may have decimals.
fn amount(text: &str) -> Option<f64> {
    text.parse()
        .ok()
        .filter(|number: &f64| number.is_finite() && *number > 0.0)
}

/// A size such as `512m` or `1.5GiB`, in bytes.
fn size(text: &str) -> Option<u64> {
    let text = text.to_ascii_lowercase();
    let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let power = match &text[number.len()..] {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        _ => return None,
    };
    // More than there is memory anywhere ends at the largest number.
    Some((amount(number.trim_end())? * 1024_f64.powi(power)) as u64)
}

/// The name of an option, and its value if that is written with it: `--a=b`, `-v=b` or `-vb`.
fn split(word: &str) -> (&str, Option<&str>) {
    if word.starts_with("--") {
        return match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word, None),
        };
    }
    match word.split_at_checked(2) {
        Some((name, value)) if !value.is_empty() => {
            (name, Some(value.strip_prefix('=').unwrap_or(value)))
        }
        _ => (word, None),
    }
}

/// The value of the option `name`: the one written with it, or the next word.
fn value(
    name: &str,
    written: Option<&str>,
    words: &mut Peekable<IntoIter<String>>,
) -> Result<String, OptionsError> {
    written
        .map(str::to_owned)
        .or_else(|| words.next())
        .ok_or_else(|| OptionsError::Value(name.to_owned()))
}

/// Reads `options`.
pub(super) fn read(options: &str) -> Result<Options, OptionsError> {
    let words = shlex::split(options).ok_or(OptionsError::Quote)?;
    let mut words = words.into_iter().peekable();
    let mut read = Options::default();
    let mut health = Health::default();
    while let Some(word) = words.next() {
        let (name, written) = split(&word);
        if !name.starts_with('-') {
            continue;
        }
        let wrong = || OptionsError::Value(name.to_owned());
        let extras = &mut read.extras;
        match name {
            "--no-healthcheck" => health.disabled = true,
            "--health-cmd" => health.command = Some(value(name, written, &mut words)?),
            "--health-retries" => {
                let retries = value(name, written, &mut words)?;
                health.retries = Some(retries.parse().map_err(|_| wrong())?);
            }
            "--health-interval" | "--health-timeout" | "--health-start-period" => {
                let time = value(name, written, &mut words)?;
                let time = Some(duration(&time).ok_or_else(wrong)?);
                match name {
                    "--health-interval" => health.interval = time,
                    "--health-timeout" => health.timeout = time,
                    _ => health.start_period = time,
                }
            }
            "--volume" | "-v" => extras.volumes.push(value(name, written, &mut words)?),
            "--tmpfs" => {
                let tmpfs = value(name, written, &mut words)?;
                let (path, how) = tmpfs.split_once(':').unwrap_or((&tmpfs, ""));
                extras.tmpfs.insert(path.to_owned(), how.to_owned());
            }
            "--cpus" => {
                let cpus = value(name, written, &mut words)?;
                let cpus = amount(&cpus).ok_or_else(wrong)?;
                extras.nano_cpus = Some((cpus * 1e9) as u64);
            }
            "--memory" | "-m" => {
                let memory = value(name, written, &mut words)?;
                extras.memory = Some(size(&memory).ok_or_else(wrong)?);
            }
            "--hostname" | "-h" => extras.hostname = Some(value(name, written, &mut words)?),
            "--user" | "-u" => extras.user = Some(value(name, written, &mut words)?),
            "--group-add" => extras.groups.push(value(name, written, &mut words)?),
            _ => {
                read.ignored.push(name.to_owned());
                // Its values, of which a switch has none.
                while words.next_if(|word| !word.starts_with('-')).is_some() {}
            }
        }
    }
    read.health = (health != Health::default()).then_some(health);
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_options_of_a_health_check() {
        let read = read(
            "--health-cmd 'pg_isready -U a' --health-interval=1m30s --health-timeout 500ms \
             --health-retries 20 --health-start-period 1h",
        )
        .unwrap()
        .health
        .unwrap();
        assert_eq!(read.command.as_deref(), Some("pg_isready -U a"));
        assert_eq!(read.interval, Some(Duration::from_secs(90)));
        assert_eq!(read.timeout, Some(Duration::from_millis(500)));
        assert_eq!(read.retries, Some(20));
        assert_eq!(read.start_period, Some(Duration::from_secs(3600)));
        assert!(!read.disabled);
    }

    #[test]
    fn reads_what_a_container_gets() {
        let read = read(
            "-v data:/data --volume=/new -v/a:/b --tmpfs /t:size=1m --tmpfs=/u --cpus 1.5 \
             -m=512m --hostname box -u 1000:1000 --group-add docker --group-add=2 \
             --no-healthcheck",
        )
        .unwrap();
        let extras = read.extras;
        assert_eq!(extras.volumes, ["data:/data", "/new", "/a:/b"]);
        assert_eq!(extras.tmpfs["/t"], "size=1m");
        assert_eq!(extras.tmpfs["/u"], "");
        assert_eq!(extras.nano_cpus, Some(1_500_000_000));
        assert_eq!(extras.memory, Some(512 * 1024 * 1024));
        assert_eq!(extras.hostname.as_deref(), Some("box"));
        assert_eq!(extras.user.as_deref(), Some("1000:1000"));
        assert_eq!(extras.groups, ["docker", "2"]);
        assert!(read.health.unwrap().disabled);
        assert!(read.ignored.is_empty());
    }

    #[test]
    fn ignores_the_other_options_and_their_values() {
        let read = read("stray --privileged --network host --cap-add=ALL -e A=1 --cpus 2").unwrap();
        assert_eq!(
            read.ignored,
            ["--privileged", "--network", "--cap-add", "-e"]
        );
        assert_eq!(read.extras.nano_cpus, Some(2_000_000_000));
        assert_eq!(read.health, None);
    }

    #[test]
    fn reads_sizes() {
        for (text, bytes) in [
            ("1", 1),
            ("2b", 2),
            ("1k", 1024),
            ("1.5GiB", 3 << 29),
            ("1TB", 1 << 40),
        ] {
            assert_eq!(size(text), Some(bytes), "{text}");
        }
    }

    #[test]
    fn refuses_wrong_values() {
        assert_eq!(read("--health-cmd 'a"), Err(OptionsError::Quote));
        for wrong in [
            "--health-cmd",
            "--health-retries many",
            "--health-interval 10",
            "--health-timeout s",
            "--health-interval 1d",
            "--health-start-period=",
            "--cpus 0",
            "--cpus many",
            "--memory 1x",
            "-v",
        ] {
            assert!(
                matches!(read(wrong), Err(OptionsError::Value(_))),
                "{wrong}"
            );
        }
    }
}
