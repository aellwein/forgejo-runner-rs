// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The cache of `actions/cache`, which the runner serves to its jobs itself.
//!
//! Each job gets a URL of its own with a random part, which says what the job may read and write:
//! the entries of its repository, and for a pull request its own ones, so that it cannot change
//! what other runs take from the cache.

mod server;
mod store;

use std::{
    collections::HashMap,
    fmt, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde_json::{Map, Value};
use tokio::net::TcpListener;
use tracing::warn;
use uuid::Uuid;

use self::store::Store;

/// Where jobs run, which says how they reach the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsOn {
    /// As processes on the machine of the runner.
    Host,
    /// In containers, which have to go over the network.
    Container,
}

/// How the cache is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub directory: PathBuf,
    /// The most bytes that the entries take.
    pub size: u64,
    /// The name or address under which jobs reach the runner, if it has to be said.
    pub host: Option<String>,
}

/// What a job may see of the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub repository: String,
    /// The ref of a pull request, whose entries are its own.
    pub isolation: Option<String>,
}

impl Scope {
    /// The scope of the job with the `github` context. `None` if it names no repository.
    #[must_use]
    pub fn of(github: &Map<String, Value>) -> Option<Self> {
        let text = |name: &str| github.get(name).and_then(Value::as_str).unwrap_or_default();
        let repository = text("repository");
        let pull_request = text("event_name") == "pull_request";
        let reference = text("ref");
        (!repository.is_empty()).then(|| Self {
            repository: repository.to_owned(),
            isolation: (pull_request || reference.starts_with("refs/pull/"))
                .then(|| reference.to_owned()),
        })
    }
}

/// What the server and the jobs share.
struct Shared {
    store: Store,
    /// The scope of each running job, by the random part of its URL.
    jobs: Mutex<HashMap<String, Scope>>,
}

impl Shared {
    fn jobs(&self) -> MutexGuard<'_, HashMap<String, Scope>> {
        // The map stays whole if a holder of the lock panics.
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The running cache server.
#[derive(Clone)]
pub struct Cache {
    shared: Arc<Shared>,
    port: u16,
    /// Where jobs on the host reach the server.
    host: String,
    /// Where jobs in containers reach it, if they can.
    container_host: Option<String>,
}

impl fmt::Debug for Cache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The jobs are secrets.
        formatter
            .debug_struct("Cache")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Cache {
    /// Opens the entries and serves them. `jobs` is [`RunsOn::Container`] if any job may run
    /// in a container.
    ///
    /// # Errors
    ///
    /// Fails if the directory cannot be used or no port can be listened on.
    pub async fn start(options: &Options, jobs: RunsOn) -> io::Result<Self> {
        let store = Store::open(&options.directory, options.size)?;
        let shared = Arc::new(Shared {
            store,
            jobs: Mutex::default(),
        });
        let (host, container_host) = match &options.host {
            Some(host) => (host.clone(), Some(host.clone())),
            None => (
                Ipv4Addr::LOCALHOST.to_string(),
                match jobs {
                    RunsOn::Host => None,
                    RunsOn::Container => outbound_address(),
                },
            ),
        };
        // Only jobs on the host: nothing else needs to reach the server.
        let bind = if container_host.is_some() {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let listener = TcpListener::bind(SocketAddr::from((bind, 0))).await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(server::serve(listener, Arc::clone(&shared)));
        Ok(Self {
            shared,
            port,
            host,
            container_host,
        })
    }

    /// Like [`start`](Self::start), for a runner that goes on without a cache: jobs can do
    /// without one. `None` if it is switched off or cannot be started.
    pub async fn optional(options: Option<&Options>, jobs: RunsOn) -> Option<Self> {
        Self::start(options?, jobs)
            .await
            .inspect_err(|error| warn!(%error, "there is no cache for jobs"))
            .ok()
    }

    /// Lets a job use the cache until the lease is dropped. `None` if the job cannot reach it.
    #[must_use]
    pub fn lease(&self, scope: Scope, job: RunsOn) -> Option<Lease> {
        let host = match job {
            RunsOn::Host => &self.host,
            RunsOn::Container => self.container_host.as_ref()?,
        };
        let token = Uuid::new_v4().simple().to_string();
        let url = format!("http://{host}:{}/{token}/", self.port);
        self.shared.jobs().insert(token.clone(), scope);
        Some(Lease {
            shared: Arc::clone(&self.shared),
            token,
            url,
        })
    }
}

/// The access of one job to the cache.
pub struct Lease {
    shared: Arc<Shared>,
    token: String,
    url: String,
}

impl Lease {
    /// The secret part of the URL, which must not be logged.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The `ACTIONS_CACHE_URL` of the job.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.shared.jobs().remove(&self.token);
    }
}

/// The address of the interface through which this machine reaches others.
fn outbound_address() -> Option<String> {
    // Connecting a UDP socket sends nothing, it only chooses the route. The address is one that
    // is reserved for documentation.
    let found = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        socket.local_addr()
    });
    for_containers(found)
}

/// The address that containers can reach, if `found` is one.
fn for_containers(found: io::Result<SocketAddr>) -> Option<String> {
    let address = found.map(|address| address.ip());
    match address {
        Ok(IpAddr::V4(address)) if !address.is_loopback() => Some(address.to_string()),
        other => {
            warn!(found = ?other, "jobs in containers cannot use the cache: no address for them");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn gives_containers_only_an_address_that_they_can_reach() {
        let found = |address: &str| for_containers(Ok(address.parse().unwrap()));

        assert_eq!(found("10.1.2.3:5").as_deref(), Some("10.1.2.3"));
        assert_eq!(found("127.0.0.1:5"), None);
        assert_eq!(found("[::1]:5"), None);
        assert_eq!(for_containers(Err(io::Error::other("no route"))), None);
    }

    #[test]
    fn keeps_the_entries_of_pull_requests_apart() {
        let scope = |event: &str, reference: &str| {
            let github = json!({ "repository": "o/r", "event_name": event, "ref": reference });
            Scope::of(github.as_object().unwrap()).unwrap().isolation
        };

        assert_eq!(scope("push", "refs/heads/main"), None);
        assert_eq!(scope("pull_request_target", "refs/heads/main"), None);
        assert_eq!(
            scope("pull_request", "refs/pull/1/head").as_deref(),
            Some("refs/pull/1/head")
        );
        assert_eq!(
            scope("workflow_call", "refs/pull/2/head").as_deref(),
            Some("refs/pull/2/head")
        );
        assert_eq!(Scope::of(&Map::new()), None);
    }
}
