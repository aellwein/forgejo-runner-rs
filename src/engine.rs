// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A client for the Docker-compatible API of Docker and Podman, on a Unix socket or over TCP. It knows
//! containers, images and commands in containers, and nothing about jobs.

mod address;
mod archive;
mod build;
mod credentials;
mod health;
mod http;
mod inspect;
mod network;
mod output;
mod port;
mod spec;
mod tls;

use std::{collections::BTreeMap, io, path::Path, time::Duration};

use bytes::Bytes;
use hyper::{Method, Response, StatusCode, body::Incoming, header::HeaderValue};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::{sync::mpsc, time};
use url::form_urlencoded;

pub use self::{
    address::{Address, AddressError},
    build::{Build, Building},
    credentials::Credentials,
    health::{Check, Health},
    inspect::State,
    port::{Port, PortError, Protocol},
    spec::{Extras, NetworkOf, Share, Spec},
    tls::{Tls, TlsError},
};

/// The longest a call may take, except those that stream their answer.
const TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Larger files are not fetched from a container.
const LARGEST_FILE: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("cannot connect to the container engine at {address}")]
    Connect {
        address: Address,
        #[source]
        source: io::Error,
    },
    #[error("the connection to the container engine failed")]
    Http(#[from] hyper::Error),
    #[error("the container engine answered {status}: {message}")]
    Refused { status: StatusCode, message: String },
    #[error("cannot read the answer of the container engine")]
    Answer(#[from] serde_json::Error),
    #[error("cannot pull the image: {0}")]
    Pull(String),
    #[error("cannot build the image: {0}")]
    Build(String),
    #[error("cannot pack or unpack a file")]
    Archive(#[from] io::Error),
    #[error("the answer of the container engine is too large")]
    TooLarge,
    #[error("the container engine did not answer in time")]
    Timeout,
}

impl EngineError {
    /// Whether the engine does not have what was asked for.
    fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Refused {
                status: StatusCode::NOT_FOUND,
                ..
            }
        )
    }
}

/// Gives up on `work` if it takes longer than a call may.
async fn within<T>(work: impl Future<Output = Result<T, EngineError>>) -> Result<T, EngineError> {
    time::timeout(TIMEOUT, work)
        .await
        .map_err(|_| EngineError::Timeout)?
}

/// What an image sets for its containers.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Image {
    /// Lines of `name=value`.
    pub env: Vec<String>,
}

/// A command to run in a running container. It holds secrets, so it has no `Debug`.
pub struct Command<'a> {
    pub arguments: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub directory: Option<&'a str>,
    /// `None` is the user of the container.
    pub user: Option<&'a str>,
}

/// A command that was started.
#[derive(Debug)]
pub struct Exec {
    pub id: String,
    /// The lines of stdout and stderr. Closes when nothing in the container can write any more.
    pub output: mpsc::Receiver<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Id {
    #[serde(alias = "ID")]
    id: String,
}

#[derive(Debug, Clone)]
pub struct Engine {
    address: Address,
    /// Only for an address on TCP.
    tls: Option<Tls>,
}

/// What a line of the progress of a pull says, or why it failed. As `docker pull` does when it
/// does not write to a terminal, this leaves out the counts of bytes.
fn pulled(line: &str) -> Result<Option<String>, EngineError> {
    let line: Value = serde_json::from_str(line)?;
    let text = |key| line.get(key).and_then(Value::as_str);
    if let Some(error) = text("error") {
        return Err(EngineError::Pull(error.to_owned()));
    }
    if line.pointer("/progressDetail/current").is_some() {
        return Ok(None);
    }
    Ok(match (text("stream"), text("id"), text("status")) {
        (Some(said), ..) => Some(said.trim_end().to_owned()),
        (None, Some(id), Some(status)) => Some(format!("{id}: {status}")),
        (None, None, Some(status)) => Some(status.to_owned()),
        (None, _, None) => None,
    })
}

fn query(pairs: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// Splits an image reference into what to pull and its tag or digest.
fn split_reference(image: &str) -> (&str, &str) {
    if let Some((name, digest)) = image.split_once('@') {
        // The tag before a digest says nothing more.
        let name = match name.rsplit_once(':') {
            Some((bare, tag)) if !tag.contains('/') => bare,
            _ => name,
        };
        return (name, digest);
    }
    match image.rsplit_once(':') {
        // A colon before a slash belongs to the port of a registry.
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (image, "latest"),
    }
}

impl Engine {
    #[must_use]
    pub fn new(address: Address) -> Self {
        Self { address, tls: None }
    }

    /// Speaks TLS, if the address is on TCP.
    #[must_use]
    pub fn with_tls(mut self, tls: Tls) -> Self {
        self.tls = matches!(self.address, Address::Tcp(_)).then_some(tls);
        self
    }

    #[must_use]
    pub fn address(&self) -> &Address {
        &self.address
    }

    /// Whether what is said to the engine, and who says it, is not protected.
    #[must_use]
    pub fn is_exposed(&self) -> bool {
        matches!(self.address, Address::Tcp(_)) && self.tls.is_none()
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, Bytes)>,
    ) -> Result<Response<Incoming>, EngineError> {
        self.send_as(method, path, body, None).await
    }

    /// As [`send`](Self::send), with `auth` for the registry that the engine asks.
    async fn send_as(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, Bytes)>,
        auth: Option<&HeaderValue>,
    ) -> Result<Response<Incoming>, EngineError> {
        // Boxed, as a TLS stream is large, and this is deep within the futures of a job.
        Box::pin(http::send(
            &self.address,
            self.tls.as_ref(),
            method,
            path,
            body,
            auth,
        ))
        .await
    }

    /// Sends a request with a JSON body, if any, and returns the body of a successful answer.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Bytes, EngineError> {
        let body = body.map(|body| ("application/json", Bytes::from(body.to_string())));
        within(async {
            let answer = self.send(method, path, body).await?;
            http::collect(answer, LARGEST_FILE).await
        })
        .await
    }

    /// # Errors
    ///
    /// Fails if the engine cannot be reached.
    pub async fn ping(&self) -> Result<(), EngineError> {
        self.call(Method::GET, "/_ping", None).await?;
        Ok(())
    }

    /// `None` if the engine does not have the image.
    ///
    /// # Errors
    ///
    /// Fails if the engine cannot tell.
    pub async fn image(&self, image: &str) -> Result<Option<Image>, EngineError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Inspect {
            config: Option<Config>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Config {
            env: Option<Vec<String>>,
        }

        let body = self
            .call(Method::GET, &format!("/images/{image}/json"), None)
            .await;
        let body = match body {
            Err(error) if error.is_not_found() => return Ok(None),
            body => body?,
        };
        let inspect: Inspect = serde_json::from_slice(&body)?;
        Ok(Some(Image {
            env: inspect
                .config
                .and_then(|config| config.env)
                .unwrap_or_default(),
        }))
    }

    /// Pulls an image from its registry, however long that takes.
    ///
    /// # Errors
    ///
    /// Fails if the image cannot be pulled.
    pub async fn pull(
        &self,
        image: &str,
        platform: Option<&str>,
        credentials: Option<&Credentials>,
        said: Option<&mpsc::Sender<String>>,
    ) -> Result<(), EngineError> {
        let (name, tag) = split_reference(image);
        let mut pairs = vec![("fromImage", name), ("tag", tag)];
        if let Some(platform) = platform {
            pairs.push(("platform", platform));
        }
        let path = format!("/images/create?{}", query(&pairs));
        let auth = credentials.map(Credentials::header).transpose()?;
        let answer = self
            .send_as(Method::POST, &path, None, auth.as_ref())
            .await?;
        output::each_line(answer, said, pulled).await
    }

    /// Creates the container `name`.
    ///
    /// # Errors
    ///
    /// Fails if the engine refuses.
    pub async fn create(
        &self,
        name: &str,
        spec: &Spec<'_>,
        platform: Option<&str>,
    ) -> Result<String, EngineError> {
        let mut pairs = vec![("name", name)];
        if let Some(platform) = platform {
            pairs.push(("platform", platform));
        }
        let path = format!("/containers/create?{}", query(&pairs));
        let body = self.call(Method::POST, &path, Some(&spec.body())).await?;
        Ok(serde_json::from_slice::<Id>(&body)?.id)
    }

    /// The output of a container from its start on, which closes when it ends.
    ///
    /// # Errors
    ///
    /// Fails if the engine cannot give it.
    pub async fn logs(&self, container: &str) -> Result<mpsc::Receiver<String>, EngineError> {
        let path = format!("/containers/{container}/logs?follow=true&stdout=true&stderr=true");
        let answer = within(self.send(Method::GET, &path, None)).await?;
        Ok(output::lines_of(answer))
    }

    /// The exit code of a container, once it has ended, however long that takes.
    ///
    /// # Errors
    ///
    /// Fails if the engine no longer knows the container.
    pub async fn wait(&self, container: &str) -> Result<i64, EngineError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Ended {
            status_code: i64,
        }
        let path = format!("/containers/{container}/wait");
        let answer = self.send(Method::POST, &path, None).await?;
        let body = http::collect(answer, LARGEST_FILE).await?;
        Ok(serde_json::from_slice::<Ended>(&body)?.status_code)
    }

    /// Ends a container at once. Its output can still be read.
    ///
    /// # Errors
    ///
    /// Fails if it goes on.
    pub async fn kill(&self, container: &str) -> Result<(), EngineError> {
        let path = format!("/containers/{container}/kill");
        self.call(Method::POST, &path, None).await?;
        Ok(())
    }

    /// # Errors
    ///
    /// Fails if the container cannot be started.
    pub async fn start(&self, container: &str) -> Result<(), EngineError> {
        let path = format!("/containers/{container}/start");
        self.call(Method::POST, &path, None).await?;
        Ok(())
    }

    /// Ends everything that runs in the container, and starts it again with its files.
    ///
    /// # Errors
    ///
    /// Fails if the container cannot be restarted.
    pub async fn restart(&self, container: &str) -> Result<(), EngineError> {
        let path = format!("/containers/{container}/restart?t=5");
        self.call(Method::POST, &path, None).await?;
        Ok(())
    }

    /// Removes a container and its anonymous volumes. A container that is not there is fine.
    ///
    /// # Errors
    ///
    /// Fails if the container stays.
    pub async fn remove(&self, container: &str) -> Result<(), EngineError> {
        let path = format!("/containers/{container}?force=true&v=true");
        match self.call(Method::DELETE, &path, None).await {
            Err(error) if error.is_not_found() => Ok(()),
            answer => answer.map(drop),
        }
    }

    /// Starts a command in a running container.
    ///
    /// # Errors
    ///
    /// Fails if the command cannot be started.
    pub async fn exec(&self, container: &str, command: &Command<'_>) -> Result<Exec, EngineError> {
        let env = spec::env_lines(command.env);
        let mut body = json!({
            "Cmd": command.arguments,
            "Env": env,
            "AttachStdout": true,
            "AttachStderr": true,
        });
        if let Some(directory) = command.directory {
            body["WorkingDir"] = directory.into();
        }
        if let Some(user) = command.user {
            body["User"] = user.into();
        }
        let path = format!("/containers/{container}/exec");
        let body = self.call(Method::POST, &path, Some(&body)).await?;
        let id = serde_json::from_slice::<Id>(&body)?.id;

        let start = json!({ "Detach": false, "Tty": false });
        let start = Bytes::from(start.to_string());
        let answer = within(self.send(
            Method::POST,
            &format!("/exec/{id}/start"),
            Some(("application/json", start)),
        ))
        .await?;
        Ok(Exec {
            id,
            output: output::lines_of(answer),
        })
    }

    /// The exit code of a command, `None` while it runs.
    ///
    /// # Errors
    ///
    /// Fails if the engine no longer knows the command.
    pub async fn exit_code(&self, exec: &str) -> Result<Option<i64>, EngineError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Inspect {
            running: bool,
            exit_code: Option<i64>,
        }
        let body = self
            .call(Method::GET, &format!("/exec/{exec}/json"), None)
            .await?;
        let inspect: Inspect = serde_json::from_slice(&body)?;
        Ok(inspect.exit_code.filter(|_| !inspect.running))
    }

    /// Writes a file into an existing directory of a container.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be written.
    pub async fn write_file(
        &self,
        container: &str,
        path: &Path,
        content: &[u8],
        mode: u32,
    ) -> Result<(), EngineError> {
        let (directory, archive) = archive::pack(path, content, mode)?;
        self.extract(container, Path::new(&directory), archive.into())
            .await
    }

    /// Unpacks a tar archive into a directory of a container.
    ///
    /// # Errors
    ///
    /// Fails if the directory does not exist or the engine refuses the archive.
    pub async fn extract(
        &self,
        container: &str,
        directory: &Path,
        archive: Bytes,
    ) -> Result<(), EngineError> {
        let path = format!(
            "/containers/{container}/archive?{}",
            query(&[("path", &directory.to_string_lossy())])
        );
        let body = ("application/x-tar", archive);
        within(async {
            let answer = self.send(Method::PUT, &path, Some(body)).await?;
            http::collect(answer, LARGEST_FILE).await
        })
        .await?;
        Ok(())
    }

    /// The content of a file of a container, `None` if there is none.
    ///
    /// # Errors
    ///
    /// Fails if it is no plain file or is too large.
    pub async fn read_file(
        &self,
        container: &str,
        path: &Path,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let path = path.to_string_lossy();
        let path = format!(
            "/containers/{container}/archive?{}",
            query(&[("path", &path)])
        );
        match self.call(Method::GET, &path, None).await {
            Err(error) if error.is_not_found() => Ok(None),
            body => Ok(Some(archive::unpack(&body?)?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_image_references() {
        for (image, name, tag) in [
            ("alpine", "alpine", "latest"),
            ("node:26-trixie", "node", "26-trixie"),
            ("host:5000/a/b", "host:5000/a/b", "latest"),
            ("host:5000/a/b:1", "host:5000/a/b", "1"),
            ("alpine@sha256:abc", "alpine", "sha256:abc"),
            ("alpine:3@sha256:abc", "alpine", "sha256:abc"),
            ("host:5000/a@sha256:abc", "host:5000/a", "sha256:abc"),
        ] {
            assert_eq!(split_reference(image), (name, tag), "{image}");
        }
    }
}
