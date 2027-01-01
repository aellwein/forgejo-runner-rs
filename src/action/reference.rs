// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `uses:` of a step that names an action in a repository.

use std::fmt::{Display, Formatter, Result as FmtResult};

use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// The instance, if the reference names one.
    instance: Option<String>,
    pub owner: String,
    pub repository: String,
    /// The directory of the action in the repository, empty for its root.
    pub path: String,
    /// A tag, a branch or a commit.
    pub git_ref: String,
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Whether `git_ref` is a name that git accepts, and nothing that a refspec reads differently.
fn is_ref(git_ref: &str) -> bool {
    !git_ref.is_empty()
        && !git_ref.starts_with(['-', '/', '^'])
        && !git_ref.ends_with(['/', '.'])
        && !git_ref.contains("..")
        && !git_ref
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
}

impl Reference {
    /// Reads `[https://host/]owner/repository[/path]@ref`.
    #[must_use]
    pub fn parse(uses: &str) -> Option<Self> {
        let (location, git_ref) = uses.split_once('@')?;
        let (instance, location) = match location.split_once("://") {
            Some((scheme @ ("https" | "http"), rest)) => {
                let (host, rest) = rest.split_once('/')?;
                (Some(format!("{scheme}://{host}")), rest)
            }
            Some(_) => return None,
            None => (None, location),
        };
        let mut parts = location.splitn(3, '/');
        let (owner, repository) = (parts.next()?, parts.next()?);
        let path = parts.next().unwrap_or_default().trim_end_matches('/');
        let safe_path = path.is_empty() || path.split('/').all(is_name);
        (is_name(owner) && is_name(repository) && safe_path && is_ref(git_ref)).then(|| Self {
            instance,
            owner: owner.to_owned(),
            repository: repository.to_owned(),
            path: path.to_owned(),
            git_ref: git_ref.to_owned(),
        })
    }

    /// Where to fetch it from. `default` is the instance of actions that name none.
    #[must_use]
    pub fn url(&self, default: &str) -> String {
        let instance = self.instance.as_deref().unwrap_or(default);
        let scheme = if instance.contains("://") {
            ""
        } else {
            "https://"
        };
        format!(
            "{scheme}{}/{}/{}",
            instance.trim_end_matches('/'),
            self.owner,
            self.repository
        )
    }
}

/// Whether both URLs are served by the same server, so that it may get the token of the other.
#[must_use]
pub fn same_server(one: &str, other: &str) -> bool {
    let origin = |url: &str| Url::parse(url).ok().map(|url| url.origin());
    matches!((origin(one), origin(other)), (Some(one), Some(other)) if one.is_tuple() && one == other)
}

impl Display for Reference {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        if let Some(instance) = &self.instance {
            write!(f, "{instance}/")?;
        }
        write!(f, "{}/{}", self.owner, self.repository)?;
        if !self.path.is_empty() {
            write!(f, "/{}", self.path)?;
        }
        write!(f, "@{}", self.git_ref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_references_to_repositories() {
        let reference = Reference::parse("actions/checkout@v4").unwrap();
        assert_eq!(
            (reference.path.as_str(), reference.git_ref.as_str()),
            ("", "v4")
        );
        assert_eq!(
            reference.url("https://code.example/"),
            "https://code.example/actions/checkout"
        );
        assert_eq!(
            reference.url("code.example"),
            "https://code.example/actions/checkout"
        );

        let uses = "http://other.example:3000/a/b/c/d@release/1.x";
        let reference = Reference::parse(uses).unwrap();
        assert_eq!(reference.path, "c/d");
        assert_eq!(
            reference.url("https://code.example"),
            "http://other.example:3000/a/b"
        );
        assert_eq!(reference.to_string(), uses);
    }

    #[test]
    fn refuses_what_is_not_a_reference() {
        for uses in [
            "actions/checkout",
            "checkout@v4",
            "./local",
            "docker://alpine:3",
            "ssh://host/a/b@v1",
            "a/..@v1",
            "a/b/../c@v1",
            "a/b@",
            "a/b@-x",
            "a/b@v1:refs/heads/main",
            "a/b@v*",
        ] {
            assert_eq!(Reference::parse(uses), None, "{uses}");
        }
    }

    #[test]
    fn knows_when_two_urls_share_a_server() {
        assert!(same_server("https://a.example/x", "https://a.example:443"));
        for other in [
            "http://a.example",
            "https://b.example",
            "https://a.example:8443",
            "https://a.example.evil",
            "nonsense",
        ] {
            assert!(!same_server("https://a.example", other), "{other}");
        }
    }
}
