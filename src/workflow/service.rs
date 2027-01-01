// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `services` of a job: containers that run beside its steps. Their values may hold
//! expressions, which are evaluated before the job starts.

use std::collections::BTreeMap;

use serde::{Deserialize, de::IgnoredAny};

use super::{Access, Env, WorkflowError, refuse_keys};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The name that steps reach it by.
    pub id: String,
    /// An empty one stands for no service.
    pub image: String,
    pub env: Env,
    pub ports: Vec<String>,
    pub command: Vec<String>,
    pub access: Access,
}

#[derive(Deserialize)]
pub(super) struct RawService {
    #[serde(default)]
    image: String,
    #[serde(default)]
    env: Env,
    #[serde(default)]
    ports: Vec<String>,
    #[serde(default)]
    cmd: Vec<String>,
    #[serde(default)]
    volumes: Vec<String>,
    #[serde(default)]
    options: String,
    #[serde(default)]
    credentials: Option<Env>,
    #[serde(flatten)]
    other: BTreeMap<String, IgnoredAny>,
}

/// The name is also that of a host in the network of the job.
fn is_name(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

impl RawService {
    pub(super) fn read(self, id: String) -> Result<Service, WorkflowError> {
        refuse_keys("service", &self.other)?;
        if !is_name(&id) {
            return Err(WorkflowError::Unsupported(format!(
                "the service name {id:?}"
            )));
        }
        Ok(Service {
            id,
            image: self.image,
            env: self.env,
            ports: self.ports,
            command: self.cmd,
            access: Access {
                volumes: self.volumes,
                options: self.options,
                credentials: self.credentials,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(id: &str, service: &str) -> Result<Service, WorkflowError> {
        let raw: RawService = serde_saphyr::from_str(service).unwrap();
        raw.read(id.to_owned())
    }

    #[test]
    fn reads_a_service() {
        let service = read(
            "db_1",
            "{ image: postgres, env: { A: 1 }, ports: [5432, '80:80'], cmd: [x], options: --a }",
        )
        .unwrap();
        assert_eq!(service.ports, ["5432", "80:80"]);
        assert_eq!(service.env["A"], "1");
        assert_eq!(service.command, ["x"]);
    }

    #[test]
    fn refuses_what_it_would_ignore() {
        for (id, service) in [
            ("db", "{ image: x, entrypoint: y }"),
            ("a b", "{ image: x }"),
            ("", "{ image: x }"),
        ] {
            assert!(read(id, service).is_err(), "{id} {service}");
        }
    }
}
