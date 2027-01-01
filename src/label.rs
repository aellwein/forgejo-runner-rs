// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runner labels, as written in `runs-on`: `name[:scheme[:argument]][?platform=os/arch]`.

use std::str::FromStr;

use thiserror::Error;

/// The image of a container label that names none.
pub const DEFAULT_IMAGE: &str = "node:26-trixie";

/// Where the jobs of a label run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    /// Directly in the environment of the runner.
    Host,
    /// In a container of the Docker-compatible API.
    Container {
        image: String,
        platform: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    pub backend: Backend,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LabelError {
    #[error("invalid label {0:?}: the name is empty or has surrounding spaces")]
    Name(String),
    #[error("invalid label {0:?}: the scheme must be `host` or `docker`")]
    Scheme(String),
    #[error("invalid label {0:?}: `host` takes no argument or options")]
    HostArgument(String),
    #[error("invalid label {0:?}: the only option is `platform`, for `docker` labels")]
    Option(String),
}

impl FromStr for Label {
    type Err = LabelError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = |error: fn(String) -> LabelError| error(text.to_owned());
        let (base, query) = match text.split_once('?') {
            Some((base, query)) => (base, Some(query)),
            None => (text, None),
        };
        let platform = query
            .map(|query| {
                query
                    .strip_prefix("platform=")
                    .filter(|value| !value.is_empty() && !value.contains('&'))
                    .ok_or_else(|| invalid(LabelError::Option))
            })
            .transpose()?;

        let mut parts = base.splitn(3, ':');
        let name = parts.next().unwrap_or_default();
        if name.is_empty() || name.trim() != name {
            return Err(invalid(LabelError::Name));
        }
        let scheme = parts.next().unwrap_or("docker");
        let argument = parts.next();

        let backend = match scheme {
            "host" if argument.is_none() && platform.is_none() => Backend::Host,
            "host" => return Err(invalid(LabelError::HostArgument)),
            "docker" => {
                let image = argument
                    .map(|argument| argument.trim_start_matches("//"))
                    .filter(|image| !image.is_empty())
                    .unwrap_or(DEFAULT_IMAGE);
                Backend::Container {
                    image: image.to_owned(),
                    platform: platform.map(str::to_owned),
                }
            }
            _ => return Err(invalid(LabelError::Scheme)),
        };

        Ok(Self {
            name: name.to_owned(),
            backend,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Label, LabelError> {
        text.parse()
    }

    fn container(image: &str, platform: Option<&str>) -> Backend {
        Backend::Container {
            image: image.to_owned(),
            platform: platform.map(str::to_owned),
        }
    }

    #[test]
    fn parses_host_labels() {
        assert_eq!(parse("self-hosted:host").unwrap().backend, Backend::Host);
    }

    #[test]
    fn parses_container_labels() {
        let label = parse("docker:docker://docker.io/node:24?platform=linux/arm64").unwrap();
        assert_eq!(label.name, "docker");
        assert_eq!(
            label.backend,
            container("docker.io/node:24", Some("linux/arm64"))
        );
    }

    #[test]
    fn defaults_to_a_container() {
        assert_eq!(
            parse("act-latest").unwrap().backend,
            container(DEFAULT_IMAGE, None)
        );
    }

    #[test]
    fn rejects_what_it_cannot_run() {
        assert!(matches!(parse("a:lxc"), Err(LabelError::Scheme(_))));
        assert!(matches!(
            parse("a:host:x"),
            Err(LabelError::HostArgument(_))
        ));
        assert!(matches!(parse("a?cpu=1"), Err(LabelError::Option(_))));
        assert!(matches!(parse(" a"), Err(LabelError::Name(_))));
        assert!(matches!(parse(""), Err(LabelError::Name(_))));
    }
}
