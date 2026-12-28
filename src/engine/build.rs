// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds an image from a `Dockerfile` and the files around it.

use std::path::Path;

use bytes::Bytes;
use hyper::Method;
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle};

use super::{Engine, EngineError, archive, http, output, query};

/// An image to build.
pub struct Build {
    pub tag: String,
    /// The path of the `Dockerfile` in the context.
    pub dockerfile: String,
    /// A tar archive of the files that the build sees.
    pub context: Bytes,
}

/// A build that is under way.
pub struct Building {
    /// What it says. Closes when it has ended.
    pub output: mpsc::Receiver<String>,
    /// Whether it succeeded. Aborting it stops the build.
    pub succeeded: JoinHandle<bool>,
}

/// What a line of the progress of a build says, or why it failed.
fn read(line: &str) -> Result<Option<String>, EngineError> {
    let line: Value = serde_json::from_str(line)?;
    if let Some(error) = line.get("error").and_then(Value::as_str) {
        return Err(EngineError::Build(error.to_owned()));
    }
    let said = line.get("stream").and_then(Value::as_str);
    Ok(said.map(|said| said.trim_end_matches('\n').to_owned()))
}

impl Engine {
    async fn follow(&self, build: Build, lines: &mpsc::Sender<String>) -> Result<(), EngineError> {
        let pairs = [
            ("t", build.tag.as_str()),
            ("dockerfile", build.dockerfile.as_str()),
            // Nothing is left of what was built on the way, also if it fails.
            ("rm", "true"),
            ("forcerm", "true"),
        ];
        let path = format!("/build?{}", query(&pairs));
        let body = ("application/x-tar", build.context);
        let answer = self.send(Method::POST, &path, Some(body)).await?;
        output::each_line(answer, |line| {
            if let Some(said) = read(line)? {
                // Lines that the log cannot take in time are not worth holding up the build.
                let _ = lines.try_send(said);
            }
            Ok(())
        })
        .await
    }

    /// Builds an image in a task of its own.
    #[must_use]
    pub fn build(&self, build: Build) -> Building {
        let (lines, output) = mpsc::channel(4096);
        let engine = self.clone();
        let succeeded = tokio::spawn(async move {
            match engine.follow(build, &lines).await {
                Ok(()) => true,
                Err(error) => {
                    let _ = lines.send(error.to_string()).await;
                    false
                }
            }
        });
        Building { output, succeeded }
    }

    /// A tar archive of what is in a directory of a container, of at most `largest` bytes.
    ///
    /// # Errors
    ///
    /// Fails if the directory cannot be read or is larger.
    pub async fn read_directory(
        &self,
        container: &str,
        path: &Path,
        largest: usize,
    ) -> Result<Bytes, EngineError> {
        let path = path.to_string_lossy();
        let path = format!(
            "/containers/{container}/archive?{}",
            query(&[("path", &path)])
        );
        let answer = self.send(Method::GET, &path, None).await?;
        let archive = http::collect(answer, largest).await?;
        Ok(archive::below(&archive)?.into())
    }
}
