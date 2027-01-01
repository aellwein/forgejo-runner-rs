// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The service containers of a job: in a network of their own, where its steps find them by name,
//! from before its first step until after its last.

use std::{collections::BTreeMap, time::Duration};

use serde_json::{Map, Value, json};
use tokio::{
    sync::mpsc,
    time::{self, Instant},
};
use tracing::warn;

use crate::{
    engine::{Check, Command, Engine, EngineError, NetworkOf, Port, Share, Spec},
    expression::{ExpressionError, Scope},
    volumes::AllowedVolumes,
    workflow::{Env, Service},
};

use super::{
    describe,
    environment::{Container, wait_for},
    extras::{self, Granted},
};

/// How often it is asked whether a service is ready.
const POLL: Duration = Duration::from_millis(500);
/// How long the removal of all of them may take, as it must not delay the report.
const CLEANUP: Duration = Duration::from_secs(30);
/// How many of the last lines of a broken service are logged.
const LAST_LINES: usize = 20;

/// A service with its expressions evaluated. It holds secrets, so it has no `Debug`.
struct Wanted {
    id: String,
    image: String,
    env: Env,
    ports: Vec<Port>,
    command: Vec<String>,
    granted: Granted,
}

/// The services of a job.
pub(super) struct Services {
    engine: Engine,
    /// The name of the network, which also starts those of the containers.
    network: String,
    wanted: Vec<Wanted>,
}

fn wanted(
    service: &Service,
    scope: &Scope<'_>,
    allowed: &AllowedVolumes,
) -> Result<Option<Wanted>, String> {
    let text = |text: &str| {
        scope
            .interpolate(text)
            .map_err(|error: ExpressionError| error.to_string())
    };
    let image = text(&service.image)?;
    if image.is_empty() {
        return Ok(None);
    }
    let env = scope
        .interpolate_values(&service.env)
        .map_err(|error| error.to_string())?;
    let mut ports = Vec::new();
    for port in &service.ports {
        let port = text(port)?.parse::<Port>();
        ports.push(port.map_err(|error| error.to_string())?);
    }
    let command = service.command.iter().map(|word| text(word));
    let command = command.collect::<Result<_, _>>();
    let granted = extras::grant(&service.access, scope, allowed)?;
    Ok(Some(Wanted {
        id: service.id.clone(),
        image,
        env,
        ports,
        command: command?,
        granted,
    }))
}

impl Services {
    /// What `services` ask for, with containers whose names start with `name`.
    pub(super) fn new(
        engine: Engine,
        name: &str,
        services: &[Service],
        scope: &Scope<'_>,
        allowed: &AllowedVolumes,
    ) -> Result<Self, String> {
        let wanted = services
            .iter()
            .filter_map(|service| wanted(service, scope, allowed).transpose())
            .collect::<Result<_, _>>()?;
        Ok(Self {
            engine,
            network: name.to_owned(),
            wanted,
        })
    }

    /// What the log of the job says about what they ask for and do not get.
    pub(super) fn notes(&self) -> impl Iterator<Item = &String> {
        self.wanted
            .iter()
            .flat_map(|service| &service.granted.notes)
    }

    /// The network that the container of the job joins to reach them.
    pub(super) fn network(&self) -> Option<&str> {
        (!self.wanted.is_empty()).then_some(self.network.as_str())
    }

    fn container(&self, service: &Wanted) -> String {
        format!("{}-service-{}", self.network, service.id)
    }

    /// Starts them, waits until they are ready, and returns the `job.services` context. What it
    /// has started stays until [`stop`](Self::stop), also if it fails.
    pub(super) async fn start(&self, said: &mpsc::Sender<String>) -> Result<Value, String> {
        // A runner that was killed may have left them.
        self.stop().await;
        let failed = |error: EngineError| describe(&error);
        self.engine
            .create_network(&self.network)
            .await
            .map_err(failed)?;
        for service in &self.wanted {
            self.run(service, said).await.map_err(|error| {
                let (id, image) = (&service.id, &service.image);
                format!(
                    "Cannot start the service {id} from {image}: {}",
                    failed(error)
                )
            })?;
        }
        let mut context = Map::new();
        for service in &self.wanted {
            let name = self.container(service);
            let ports = match self.ready(&name).await {
                Ok(ports) => ports,
                Err(why) => {
                    for line in self.last_lines(&name).await.unwrap_or_default() {
                        // Nobody listens any more.
                        let _ = said.send(line).await;
                    }
                    return Err(format!("The service {} {why}", service.id));
                }
            };
            context.insert(
                service.id.clone(),
                json!({ "id": name, "network": self.network, "ports": ports }),
            );
        }
        Ok(context.into())
    }

    async fn run(&self, service: &Wanted, said: &mpsc::Sender<String>) -> Result<(), EngineError> {
        let credentials = service.granted.credentials.as_ref();
        Container::image(&self.engine, &service.image, None, credentials, Some(said)).await?;
        let name = self.container(service);
        let spec = Spec {
            image: &service.image,
            entrypoint: None,
            arguments: &service.command,
            env: &service.env,
            directory: None,
            share: Share::Nothing,
            network: Some(NetworkOf {
                name: &self.network,
                alias: Some(&service.id),
            }),
            ports: &service.ports,
            health: service.granted.health.as_ref(),
            extras: Some(&service.granted.extras),
        };
        let id = self.engine.create(&name, &spec, None).await?;
        self.engine.start(&id).await
    }

    /// Waits for the service in `container`, and returns its ports.
    async fn ready(&self, container: &str) -> Result<BTreeMap<String, String>, String> {
        let started = Instant::now();
        loop {
            let state = self.engine.inspect(container).await;
            let state = state.map_err(|e| format!("cannot be asked for: {}", describe(&e)))?;
            if !state.running {
                return Err(format!("ended with exit code {}", state.exit_code));
            }
            let healthy = match &state.check {
                Some(check) => self.passes(container, check).await,
                None => true,
            };
            if healthy {
                return Ok(state
                    .ports
                    .into_iter()
                    .map(|(port, host)| {
                        let number = port.split('/').next().unwrap_or(&port).to_owned();
                        (number, host.to_string())
                    })
                    .collect());
            }
            let patience = state.check.map_or_default(|check| check.patience);
            if started.elapsed() > patience {
                return Err("did not become healthy".to_owned());
            }
            time::sleep(POLL).await;
        }
    }

    /// Runs the health check once.
    async fn passes(&self, container: &str, check: &Check) -> bool {
        let command = Command {
            arguments: &check.command,
            env: &BTreeMap::new(),
            directory: None,
            user: None,
        };
        let run = async {
            let mut exec = self.engine.exec(container, &command).await?;
            while exec.output.recv().await.is_some() {}
            wait_for(&self.engine, &exec.id).await
        };
        matches!(time::timeout(check.timeout, run).await, Ok(Ok(0)))
    }

    /// The end of what a container that is to be removed wrote.
    async fn last_lines(&self, container: &str) -> Result<Vec<String>, EngineError> {
        // Its output ends once it is killed, which fails if it has ended.
        let _ = self.engine.kill(container).await;
        let mut lines = Vec::new();
        let mut output = self.engine.logs(container).await?;
        while let Some(line) = output.recv().await {
            lines.push(line);
        }
        Ok(lines.split_off(lines.len().saturating_sub(LAST_LINES)))
    }

    /// Removes the containers and the network. What cannot be removed is left.
    pub(super) async fn stop(&self) {
        if self.wanted.is_empty() {
            return;
        }
        let remove = async {
            for service in &self.wanted {
                self.engine.remove(&self.container(service)).await?;
            }
            self.engine.remove_network(&self.network).await
        };
        let removed = time::timeout(CLEANUP, remove).await;
        if let Err(error) = removed.unwrap_or(Err(EngineError::Timeout)) {
            warn!(error = %describe(&error), "cannot remove the services");
        }
    }
}
