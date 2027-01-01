// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `container` of a job: what its steps run in, instead of where its label says. Its values may
//! hold expressions, which are evaluated before the job starts.

use std::{collections::BTreeMap, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{Error, IgnoredAny, MapAccess, Visitor, value::MapAccessDeserializer},
};

use super::{Env, WorkflowError, refuse_keys};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct JobContainer {
    /// An empty one stands for no container.
    pub image: String,
    pub env: Env,
    pub access: Access,
}

/// What a container may ask of the engine and of a registry.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct Access {
    #[serde(default)]
    pub volumes: Vec<String>,
    /// Options as of `docker create`.
    #[serde(default)]
    pub options: String,
    /// The `username` and `password` of the registry of the image.
    #[serde(default)]
    pub credentials: Option<Env>,
}

/// Written as the name of the image, or with more about it.
pub(super) enum RawContainer {
    Image(String),
    Described(Described),
}

/// Not `untagged`, which would forget how to read a number as text.
impl<'de> Deserialize<'de> for RawContainer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Written)
    }
}

struct Written;

impl<'de> Visitor<'de> for Written {
    type Value = RawContainer;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the name of an image or a container")
    }

    fn visit_str<E: Error>(self, image: &str) -> Result<Self::Value, E> {
        Ok(RawContainer::Image(image.to_owned()))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Described::deserialize(MapAccessDeserializer::new(map)).map(RawContainer::Described)
    }
}

#[derive(Deserialize)]
pub(super) struct Described {
    #[serde(default)]
    image: String,
    #[serde(default)]
    env: Env,
    #[serde(default)]
    volumes: Vec<String>,
    #[serde(default)]
    options: String,
    #[serde(default)]
    credentials: Option<Env>,
    /// Steps reach the container through the engine, so there is nothing to publish.
    #[serde(default, rename = "ports")]
    _ports: Option<IgnoredAny>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

impl RawContainer {
    pub(super) fn read(self) -> Result<JobContainer, WorkflowError> {
        match self {
            Self::Image(image) => Ok(JobContainer {
                image,
                env: Env::new(),
                access: Access::default(),
            }),
            Self::Described(described) => {
                refuse_keys("container", &described.other)?;
                Ok(JobContainer {
                    image: described.image,
                    env: described.env,
                    access: Access {
                        volumes: described.volumes,
                        options: described.options,
                        credentials: described.credentials,
                    },
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(container: &str) -> Result<JobContainer, WorkflowError> {
        let raw: RawContainer = serde_saphyr::from_str(container).unwrap();
        raw.read()
    }

    #[test]
    fn reads_an_image_and_its_environment() {
        let image = read("alpine:3").unwrap();
        assert_eq!(image.image, "alpine:3");
        assert!(image.env.is_empty());

        let described = read("{ image: a, env: { TEXT: b, NUMBER: 1, FLAG: true } }").unwrap();
        assert_eq!(described.image, "a");
        let env: Vec<_> = described.env.iter().collect();
        let expected = [("FLAG", "true"), ("NUMBER", "1"), ("TEXT", "b")];
        assert_eq!(env.len(), expected.len());
        for ((name, value), wanted) in env.into_iter().zip(expected) {
            assert_eq!((name.as_str(), value.as_str()), wanted);
        }
    }

    #[test]
    fn is_a_name_or_a_mapping() {
        let read = serde_saphyr::from_str::<RawContainer>("[a]");
        let why = read
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(why.contains("the name of an image or a container"), "{why}");
    }

    #[test]
    fn reads_what_it_asks_of_the_engine() {
        let described = read(
            "{ image: a, volumes: [a:/b], ports: [80], options: --cpus 1, \
             credentials: { username: u, password: p } }",
        )
        .unwrap();
        assert_eq!(described.access.volumes, ["a:/b"]);
        assert_eq!(described.access.options, "--cpus 1");
        assert_eq!(described.access.credentials.unwrap()["username"], "u");
    }

    #[test]
    fn refuses_what_it_does_not_do() {
        let read = read("{ image: a, entrypoint: x }");
        assert!(matches!(read, Err(WorkflowError::Unsupported(_))));
    }
}
