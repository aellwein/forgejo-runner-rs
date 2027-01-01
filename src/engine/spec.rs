// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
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

/// What a container gets on top, as a workflow asks for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extras {
    /// As for `docker create --volume`.
    pub volumes: Vec<String>,
    /// Paths that are kept in memory, with how.
    pub tmpfs: BTreeMap<String, String>,
    /// In billionths of a CPU.
    pub nano_cpus: Option<u64>,
    /// In bytes.
    pub memory: Option<u64>,
    pub hostname: Option<String>,
    pub user: Option<String>,
    /// Groups that the user is in as well.
    pub groups: Vec<String>,
}

impl Extras {
    /// Adds them to `body`, a container as the engine reads it.
    fn add_to(&self, body: &mut Value) {
        let host = &mut body["HostConfig"];
        // A volume without a source is new.
        let (binds, new): (Vec<_>, Vec<_>) =
            self.volumes.iter().partition(|volume| volume.contains(':'));
        if !binds.is_empty() {
            host["Binds"] = json!(binds);
        }
        for target in new {
            let mount = json!({ "Type": "volume", "Target": target });
            match host["Mounts"].as_array_mut() {
                Some(mounts) => mounts.push(mount),
                None => host["Mounts"] = json!([mount]),
            }
        }
        if !self.tmpfs.is_empty() {
            host["Tmpfs"] = json!(self.tmpfs);
        }
        if let Some(cpus) = self.nano_cpus {
            host["NanoCpus"] = cpus.into();
        }
        if let Some(memory) = self.memory {
            host["Memory"] = memory.into();
        }
        if !self.groups.is_empty() {
            host["GroupAdd"] = json!(self.groups);
        }
        if let Some(hostname) = &self.hostname {
            body["Hostname"] = json!(hostname);
        }
        if let Some(user) = &self.user {
            body["User"] = json!(user);
        }
    }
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
    pub extras: Option<&'a Extras>,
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
        if let Some(extras) = self.extras {
            extras.add_to(&mut body);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_what_a_workflow_asks_for() {
        let env = BTreeMap::new();
        let extras = Extras {
            volumes: ["data:/data", "/new", "/other"].map(str::to_owned).into(),
            tmpfs: BTreeMap::from([("/t".to_owned(), "size=1m".to_owned())]),
            nano_cpus: Some(1),
            memory: Some(2),
            hostname: Some("box".to_owned()),
            user: Some("1000".to_owned()),
            groups: vec!["docker".to_owned()],
        };
        let spec = Spec {
            image: "a",
            entrypoint: None,
            arguments: &[],
            env: &env,
            directory: None,
            share: Share::Nothing,
            network: None,
            ports: &[],
            health: None,
            extras: Some(&extras),
        };

        let body = spec.body();

        assert_eq!(
            body["HostConfig"],
            json!({
                "Binds": ["data:/data"],
                "Mounts": [
                    { "Type": "volume", "Target": "/new" },
                    { "Type": "volume", "Target": "/other" },
                ],
                "Tmpfs": { "/t": "size=1m" },
                "NanoCpus": 1,
                "Memory": 2,
                "GroupAdd": ["docker"],
            })
        );
        assert_eq!(body["Hostname"], "box");
        assert_eq!(body["User"], "1000");
    }
}
