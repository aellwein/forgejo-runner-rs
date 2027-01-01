// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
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
    /// A container image, which is run as it is.
    Image(Image),
}

/// The name of a container image, safe to put into a request to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image(String);

impl Image {
    /// Reads `docker://name`.
    #[must_use]
    pub fn parse(uses: &str) -> Option<Self> {
        let name = uses.strip_prefix("docker://")?;
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:@+".contains(c);
        (!name.is_empty() && name.chars().all(plain) && !name.contains(".."))
            .then(|| Self(name.to_owned()))
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// Whether the relative `path` stays in the directory that it starts from.
pub(super) fn is_inside(path: &str) -> bool {
    path.split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains(char::is_control))
}

impl Uses {
    /// Reads `./path`, `docker://image` or a [`Reference`].
    #[must_use]
    pub fn parse(uses: &str) -> Option<Self> {
        if uses.starts_with("docker://") {
            return Image::parse(uses).map(Self::Image);
        }
        let Some(path) = uses.strip_prefix("./") else {
            return Reference::parse(uses).map(Self::Repository);
        };
        let path = path.trim_end_matches('/');
        (path.is_empty() || is_inside(path)).then(|| Self::Local(path.to_owned()))
    }
}

impl Display for Uses {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::Repository(reference) => reference.fmt(f),
            Self::Local(path) => write!(f, "./{path}"),
            Self::Image(image) => write!(f, "docker://{}", image.name()),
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
    fn reads_images() {
        for uses in [
            "docker://alpine",
            "docker://registry.example:5000/a/b:1.0",
            "docker://alpine@sha256:abc",
        ] {
            let read = Uses::parse(uses).unwrap();
            assert!(matches!(read, Uses::Image(_)), "{uses}");
            assert_eq!(read.to_string(), uses);
        }
        for uses in [
            "docker://",
            "docker://a b",
            "docker://a/../b",
            "docker://a?b=c",
        ] {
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
