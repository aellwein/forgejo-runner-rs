// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Brings the actions of a job to where its steps run.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::{Map, Value};
use tokio::task;
use tracing::warn;

use crate::{
    action::{self, Action, ActionError, Credentials, Manifest, Reference, Runs},
    job::{directories::Directories, environment::Environment, environment::describe},
    workflow::{Job, Run, Step},
};

/// Composite actions that use each other may go this deep.
const DEPTH: usize = 10;

/// The action of a step, where the step can run it.
pub(super) struct Used {
    pub(super) reference: Reference,
    pub(super) manifest: Manifest,
    pub(super) directory: PathBuf,
    /// The actions of the steps of a composite action, one for each step.
    pub(super) steps: Vec<Option<Used>>,
}

impl Used {
    /// Whether the action, or one that it uses, has something to run before the steps of the job.
    pub(super) fn has_pre(&self) -> bool {
        match &self.manifest.runs {
            Runs::Node(node) => node.pre.is_some(),
            Runs::Composite(_) => self.steps.iter().flatten().any(Self::has_pre),
        }
    }

    /// Like [`has_pre`](Self::has_pre), for after the steps.
    pub(super) fn has_post(&self) -> bool {
        match &self.manifest.runs {
            Runs::Node(node) => node.post.is_some(),
            Runs::Composite(_) => self.steps.iter().flatten().any(Self::has_post),
        }
    }
}

/// Interrupts a fetch that is no longer waited for.
struct Interrupt(Arc<AtomicBool>);

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What brings actions into a job.
struct Bring<'a> {
    github: &'a Map<String, Value>,
    /// Where a repository is kept while it is fetched.
    scratch: &'a Path,
    directories: &'a Directories,
    environment: &'a Environment,
    fetched: HashMap<String, Action>,
}

/// Fetches and unpacks the action of every step that uses one, and those that composite actions
/// use. Returns them in the order of the steps.
///
/// An error tells why the job cannot run.
pub(super) async fn prepare(
    job: &Job,
    github: &Map<String, Value>,
    scratch: &Path,
    directories: &Directories,
    environment: &Environment,
) -> Result<Vec<Option<Used>>, String> {
    let mut bring = Bring {
        github,
        scratch,
        directories,
        environment,
        fetched: HashMap::new(),
    };
    bring.steps(&job.steps, "", 0).await
}

impl Bring<'_> {
    /// The actions of `steps`, whose places start with `prefix`.
    async fn steps(
        &mut self,
        steps: &[Step],
        prefix: &str,
        depth: usize,
    ) -> Result<Vec<Option<Used>>, String> {
        let mut used = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            used.push(match &step.run {
                Run::Script { .. } => None,
                Run::Action { reference, .. } => {
                    let id = format!("{prefix}{index}");
                    Some(Box::pin(self.action(reference, &id, depth)).await?)
                }
            });
        }
        Ok(used)
    }

    async fn action(
        &mut self,
        reference: &Reference,
        id: &str,
        depth: usize,
    ) -> Result<Used, String> {
        let cannot = |reason: String| format!("Cannot use the action {reference}: {reason}.");
        if depth == DEPTH {
            return Err(cannot(format!("actions are nested more than {DEPTH} deep")));
        }
        let name = reference.to_string();
        let action = match self.fetched.get(&name) {
            Some(action) => action.clone(),
            None => {
                let action = fetch(reference, self.github, self.scratch)
                    .await
                    .map_err(|error| cannot(describe(&error)))?;
                self.fetched.insert(name, action.clone());
                action
            }
        };
        let directory = self.directories.action(id);
        self.environment
            .unpack(&directory, action.files)
            .await
            .map_err(|error| cannot(describe(&error)))?;
        let steps = match &action.manifest.runs {
            Runs::Node(_) => Vec::new(),
            Runs::Composite(composite) => {
                self.steps(&composite.steps, &format!("{id}-"), depth + 1)
                    .await?
            }
        };
        Ok(Used {
            reference: reference.clone(),
            manifest: action.manifest,
            directory: directory.join(&reference.path),
            steps,
        })
    }
}

async fn fetch(
    reference: &Reference,
    github: &Map<String, Value>,
    scratch: &Path,
) -> Result<Action, ActionError> {
    let text = |name: &str| github.get(name).and_then(Value::as_str);
    let default = ["forgejo_default_actions_url", "default_actions_url"]
        .into_iter()
        .find_map(text)
        .or_else(|| text("server_url"))
        .unwrap_or_default();
    let url = reference.url(default);
    // Only the instance of the job may see its token. The scheme is part of what has to match, so
    // the token of an `https` instance never goes out in clear text.
    let credentials = text("token")
        .filter(|_| action::same_server(&url, text("server_url").unwrap_or_default()))
        .map(|token| Credentials {
            username: "token".to_owned(),
            password: token.to_owned(),
        });

    let interrupt = Interrupt(Arc::default());
    let flag = Arc::clone(&interrupt.0);
    let (reference, scratch) = (reference.clone(), scratch.to_path_buf());
    // Fetching blocks, and goes on after the job stops waiting until it sees the flag.
    task::spawn_blocking(move || {
        create_scratch(&scratch)?;
        let action = action::fetch(&reference, &url, credentials, &scratch, &flag);
        if let Err(error) = fs::remove_dir_all(&scratch) {
            warn!(%error, "cannot remove a fetched repository");
        }
        action
    })
    .await
    .map_err(io::Error::other)?
}

/// Creates an empty directory that other users of the machine cannot open.
fn create_scratch(scratch: &Path) -> io::Result<()> {
    match fs::remove_dir_all(scratch) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(parent) = scratch.parent() {
        fs::create_dir_all(parent)?;
    }
    DirBuilder::new().mode(0o700).create(scratch)
}
