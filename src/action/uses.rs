// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the `uses:` of a step names.

use std::fmt::{Display, Formatter, Result as FmtResult};

use crate::action::Reference;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uses {
    /// An action in a repository, which is fetched.
    Repository(Reference),
    /// An action in the workspace, as a path in it. It is empty for the workspace itself.
    Local(String),
}

impl Uses {
    /// Reads `./path` or a [`Reference`].
    #[must_use]
    pub fn parse(uses: &str) -> Option<Self> {
        let Some(path) = uses.strip_prefix("./") else {
            return Reference::parse(uses).map(Self::Repository);
        };
        let path = path.trim_end_matches('/');
        let inside = path.is_empty()
            || path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.contains(char::is_control));
        inside.then(|| Self::Local(path.to_owned()))
    }
}

impl Display for Uses {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::Repository(reference) => reference.fmt(f),
            Self::Local(path) => write!(f, "./{path}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_paths_in_the_workspace() {
        for (uses, path) in [
            ("./.forgejo/actions/a b", ".forgejo/actions/a b"),
            ("./here/", "here"),
            ("./", ""),
        ] {
            let read = Uses::parse(uses).unwrap();
            assert_eq!(read, Uses::Local(path.to_owned()), "{uses}");
            assert_eq!(read.to_string(), format!("./{path}"));
        }
        for uses in ["./..", "./a/../b", "./a//b", "./a/./b", "./a\nb", "../a"] {
            assert_eq!(Uses::parse(uses), None, "{uses}");
        }
    }

    #[test]
    fn reads_repositories() {
        let read = Uses::parse("actions/checkout@v4").unwrap();
        assert_eq!(read.to_string(), "actions/checkout@v4");
        assert!(matches!(read, Uses::Repository(_)));
    }
}
