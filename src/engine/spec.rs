// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a container is created with.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// Marks the containers that runners started.
const LABEL: &str = "forgejo-runner-rs";

/// What a container shares with others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share<'a> {
    /// A new volume at this path, which goes with the container.
    Volume(&'a str),
    /// The directory of the machine of the engine, at the same path.
    Bind(&'a str),
    /// The volumes and the network of this container.
    Container(&'a str),
}

/// A container to create. It holds secrets, so it has no `Debug`.
pub struct Spec<'a> {
    pub image: &'a str,
    /// `None` leaves what the image sets.
    pub entrypoint: Option<&'a [String]>,
    pub arguments: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub directory: Option<&'a str>,
    pub share: Share<'a>,
}

impl Spec<'_> {
    /// As the engine reads it.
    pub(super) fn body(&self) -> Value {
        let env: Vec<String> = self
            .env
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let host = match self.share {
            Share::Volume(path) => json!({ "Mounts": [{ "Type": "volume", "Target": path }] }),
            // Like the jobs on the host, it uses the network of the machine.
            Share::Bind(path) => json!({
                "Mounts": [{ "Type": "bind", "Source": path, "Target": path }],
                "NetworkMode": "host",
            }),
            Share::Container(id) => json!({
                "VolumesFrom": [id],
                "NetworkMode": format!("container:{id}"),
            }),
        };
        let mut body = json!({
            "Image": self.image,
            "Cmd": self.arguments,
            "Env": env,
            "Labels": { LABEL: "job" },
            "HostConfig": host,
        });
        if let Some(entrypoint) = self.entrypoint {
            body["Entrypoint"] = json!(entrypoint);
        }
        if let Some(directory) = self.directory {
            body["WorkingDir"] = directory.into();
        }
        body
    }
}
