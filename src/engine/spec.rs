// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a container is created with.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{Health, Port};

/// Marks the containers that runners started.
const LABEL: &str = "forgejo-runner-rs";

/// The variables as the engine reads them, as lines of `name=value`.
pub(super) fn env_lines(env: &BTreeMap<String, String>) -> Vec<String> {
    env.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

/// What a container shares with others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share<'a> {
    /// A new volume at this path, which goes with the container.
    Volume(&'a str),
    /// The directory of the machine of the engine, at the same path.
    Bind(&'a str),
    /// The volumes and the network of this container.
    Container(&'a str),
    Nothing,
}

/// The network of its own that a container joins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkOf<'a> {
    pub name: &'a str,
    /// A name that others in the network find it by.
    pub alias: Option<&'a str>,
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
    /// `None` leaves the network to the engine and to what it shares.
    pub network: Option<NetworkOf<'a>>,
    pub ports: &'a [Port],
    pub health: Option<&'a Health>,
}

impl Spec<'_> {
    /// As the engine reads it.
    pub(super) fn body(&self) -> Value {
        let env = env_lines(self.env);
        let mut host = match self.share {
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
            Share::Nothing => json!({}),
        };
        if let Some(network) = self.network {
            host["NetworkMode"] = network.name.into();
        }
        let mut exposed = Map::new();
        let mut bindings = BTreeMap::<String, Vec<Value>>::new();
        for port in self.ports {
            exposed.insert(port.key(), json!({}));
            bindings.entry(port.key()).or_default().push(json!({
                "HostIp": port.address.map_or_default(|address| address.to_string()),
                "HostPort": port.host.map_or_default(|host| host.to_string()),
            }));
        }
        if !bindings.is_empty() {
            host["PortBindings"] = json!(bindings);
        }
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
        if !exposed.is_empty() {
            body["ExposedPorts"] = exposed.into();
        }
        if let Some(health) = self.health {
            body["Healthcheck"] = health.body();
        }
        if let Some(NetworkOf {
            name,
            alias: Some(alias),
        }) = self.network
        {
            body["NetworkingConfig"] =
                json!({ "EndpointsConfig": { name: { "Aliases": [alias] } } });
        }
        body
    }
}
