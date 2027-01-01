// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which volumes and directories of the engine the containers of a workflow may mount.

use std::{
    path::{Component, Path},
    str::FromStr,
};

use glob::{Pattern, PatternError};

/// Patterns for the names of volumes and the directories that may be mounted. None by default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowedVolumes(Vec<Pattern>);

impl AllowedVolumes {
    /// Whether the volume `written` as for `docker create --volume` may be mounted. One without a
    /// source is new and goes with its container, so it always may.
    #[must_use]
    pub fn allows(&self, written: &str) -> bool {
        let Some((source, _)) = written.split_once(':') else {
            return true;
        };
        // Would lead out of what a pattern allows.
        let climbs = Path::new(source)
            .components()
            .any(|part| part == Component::ParentDir);
        !climbs && self.0.iter().any(|pattern| pattern.matches(source))
    }
}

impl FromStr for AllowedVolumes {
    type Err = PatternError;

    /// Reads patterns separated by commas. `*` stands for any characters, also `/`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split(',')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(Pattern::new)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_what_a_pattern_names_and_new_volumes() {
        let allowed: AllowedVolumes = "data, /srv/cache/* ".parse().unwrap();

        for volume in ["/new", "data:/data", "/srv/cache/a/b:/cache:ro"] {
            assert!(allowed.allows(volume), "{volume}");
        }
        for volume in [
            "other:/data",
            "/srv:/srv",
            "/srv/cache/../../etc:/etc",
            "/var/run/docker.sock:/var/run/docker.sock",
        ] {
            assert!(!allowed.allows(volume), "{volume}");
        }
    }

    #[test]
    fn allows_nothing_without_patterns_and_all_with_two_stars() {
        assert!(!AllowedVolumes::default().allows("data:/data"));
        let all: AllowedVolumes = "**".parse().unwrap();
        assert!(all.allows("/:/host"));
        assert!("[".parse::<AllowedVolumes>().is_err());
    }
}
