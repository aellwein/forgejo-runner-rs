// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the engine tells of a container.

use std::collections::BTreeMap;

use hyper::Method;
use serde::Deserialize;

use super::{Check, Engine, EngineError, health::Told};

pub struct State {
    pub running: bool,
    pub exit_code: i64,
    pub check: Option<Check>,
    /// Which port of the machine passes on to each port of the container, such as `80/tcp`.
    pub ports: BTreeMap<String, u16>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspect {
    state: Status,
    config: Config,
    network_settings: Option<Network>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    running: bool,
    exit_code: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Config {
    healthcheck: Option<Told>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Network {
    ports: Option<BTreeMap<String, Option<Vec<Binding>>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_port: String,
}

impl Engine {
    /// # Errors
    ///
    /// Fails if the engine does not know the container.
    pub async fn inspect(&self, container: &str) -> Result<State, EngineError> {
        let path = format!("/containers/{container}/json");
        let body = self.call(Method::GET, &path, None).await?;
        let inspect: Inspect = serde_json::from_slice(&body)?;
        let ports = inspect
            .network_settings
            .and_then(|network| network.ports)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(port, bindings)| {
                let host = bindings?.first()?.host_port.parse().ok()?;
                Some((port, host))
            })
            .collect();
        Ok(State {
            running: inspect.state.running,
            exit_code: inspect.state.exit_code,
            check: inspect.config.healthcheck.and_then(Told::check),
            ports,
        })
    }
}
