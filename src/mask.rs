// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps secrets out of the log.

use std::{cmp::Reverse, fmt};

/// Lines of a secret with several lines that are shorter than this would hide too much, such as
/// every brace of the log.
const SHORTEST_LINE: usize = 4;

/// Replaces secrets by `***`. Its `Debug` does not show them.
#[derive(Default)]
pub struct Masker {
    /// The longest first, so that no secret is replaced only in part.
    secrets: Vec<String>,
}

impl fmt::Debug for Masker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Masker(..)")
    }
}

impl Masker {
    pub fn add(&mut self, secret: &str) {
        let lines = secret.lines().count();
        for line in secret.lines() {
            let line = if lines > 1 { line.trim() } else { line };
            let long_enough = lines == 1 || line.len() >= SHORTEST_LINE;
            if long_enough && !line.trim().is_empty() && !self.secrets.iter().any(|s| s == line) {
                self.secrets.push(line.to_owned());
            }
        }
        self.secrets.sort_by_key(|secret| Reverse(secret.len()));
    }

    #[must_use]
    pub fn mask(&self, mut text: String) -> String {
        for secret in &self.secrets {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), "***");
            }
        }
        text
    }

    #[must_use]
    pub fn finds_secret_in(&self, text: &str) -> bool {
        self.secrets
            .iter()
            .any(|secret| text.contains(secret.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_secrets_and_each_line_of_long_ones() {
        let mut masker = Masker::default();
        masker.add("abc");
        masker.add("abcdef");
        masker.add("{\n  first-part\n  second-part\n}");
        masker.add(" ");
        masker.add("");
        assert_eq!(
            masker.mask("abcdef abc { first-part } second-part".to_owned()),
            "*** *** { *** } ***"
        );
        assert!(masker.finds_secret_in("xabcx"));
        assert!(!masker.finds_secret_in("{ }"));
        assert_eq!(format!("{masker:?}"), "Masker(..)");
    }
}
