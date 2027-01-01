// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Brings the actions of a job to where its steps run: those of repositories before the first step,
//! and those in the workspace when their step is about to run.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Display,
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
    action::{
        self, Action, ActionError, Container, Credentials, Image, Manifest, Reference, Runs,
        Source, Uses,
    },
    job::{directories::Directories, environment::Environment, environment::describe},
    workflow::{Run, Step},
};

/// Composite actions that use each other may go this deep.
const DEPTH: usize = 10;

/// The action of a step, where the step can run it.
pub(super) struct Used {
    pub(super) uses: Uses,
    pub(super) manifest: Manifest,
    pub(super) directory: PathBuf,
    /// The actions of the steps of a composite action, one for each step. `None` for scripts, and
    /// for actions in the workspace.
    pub(super) steps: Vec<Option<Arc<Used>>>,
}

impl Used {
    /// Whether the action, or one that it uses, has something to run before the steps of the job.
    /// Actions in the workspace are not known by then.
    pub(super) fn has_pre(&self) -> bool {
        match &self.manifest.runs {
            Runs::Node(node) => node.pre.is_some(),
            Runs::Container(container) => container.pre.is_some(),
            Runs::Composite(_) => self.steps.iter().flatten().any(|used| used.has_pre()),
        }
    }

    /// Like [`has_pre`](Self::has_pre), for after the steps. An action in the workspace may have
    /// something.
    pub(super) fn has_post(&self) -> bool {
        match &self.manifest.runs {
            Runs::Node(node) => node.post.is_some(),
            Runs::Container(container) => container.post.is_some(),
            Runs::Composite(composite) => {
                composite.steps.iter().zip(&self.steps).any(|(step, used)| {
                    used.as_ref().map_or_else(
                        || matches!(step.run, Run::Action { .. }),
                        |used| used.has_post(),
                    )
                })
            }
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
pub(super) struct Bring<'a> {
    github: &'a Map<String, Value>,
    /// Where a repository is kept while it is fetched.
    scratch: PathBuf,
    directories: &'a Directories,
    environment: &'a Environment,
    fetched: HashMap<String, Action>,
}

fn cannot_use(uses: &impl Display, reason: &str) -> String {
    format!("Cannot use the action {uses}: {reason}.")
}

impl<'a> Bring<'a> {
    pub(super) fn new(
        github: &'a Map<String, Value>,
        scratch: PathBuf,
        directories: &'a Directories,
        environment: &'a Environment,
    ) -> Self {
        Self {
            github,
            scratch,
            directories,
            environment,
            fetched: HashMap::new(),
        }
    }

    /// Fetches and unpacks the action of every step that names a repository, and those that
    /// composite actions use. Returns them in the order of the `steps`, whose places start with
    /// `prefix`.
    ///
    /// An error tells why the job cannot run.
    pub(super) async fn steps(
        &mut self,
        steps: &[Step],
        prefix: &str,
        depth: usize,
    ) -> Result<Vec<Option<Arc<Used>>>, String> {
        let mut used = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            used.push(match &step.run {
                Run::Action {
                    uses: Uses::Repository(reference),
                    ..
                } => {
                    let id = format!("{prefix}{index}");
                    let action = Box::pin(self.repository(reference, &id, depth)).await?;
                    Some(Arc::new(action))
                }
                Run::Action {
                    uses: Uses::Image(image),
                    ..
                } => Some(Arc::new(self.image(image))),
                Run::Script { .. } | Run::Action { .. } => None,
            });
        }
        Ok(used)
    }

    /// The action of a step that names an image, which needs nothing to be fetched.
    fn image(&self, image: &Image) -> Used {
        let container = Container {
            image: Source::Image(image.clone()),
            entrypoint: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            pre: None,
            pre_if: None,
            post: None,
            post_if: None,
        };
        Used {
            uses: Uses::Image(image.clone()),
            manifest: Manifest {
                inputs: BTreeMap::new(),
                runs: Runs::Container(container),
            },
            directory: self.directories.workspace(),
            steps: Vec::new(),
        }
    }

    /// Reads the action in the directory `path` of the workspace, for the step `id`.
    ///
    /// An error tells why the step cannot run.
    pub(super) async fn local(&mut self, path: &str, id: &str) -> Result<Used, String> {
        let uses = Uses::Local(path.to_owned());
        let cannot = |reason: String| cannot_use(&uses, &reason);
        // Each composite action around the step adds a part to its place.
        let depth = id.matches('-').count();
        if depth >= DEPTH {
            return Err(cannot(format!("actions are nested more than {DEPTH} deep")));
        }
        let mut directory = self.directories.workspace();
        directory.extend(path.split('/').filter(|part| !part.is_empty()));
        let mut found = None;
        for name in ["action.yml", "action.yaml"] {
            let text = self
                .environment
                .read(&directory.join(name))
                .await
                .map_err(|error| cannot(describe(&error)))?;
            if !text.is_empty() {
                found = Some(text);
                break;
            }
        }
        let text = found.ok_or_else(|| {
            cannot("there is no `action.yml`; was the repository checked out?".to_owned())
        })?;
        let manifest = Manifest::parse(&text).map_err(|error| cannot(describe(&error)))?;
        let steps = self.composed(&manifest, id, depth).await?;
        Ok(Used {
            uses,
            manifest,
            directory,
            steps,
        })
    }

    /// The actions of the steps of a composite action.
    async fn composed(
        &mut self,
        manifest: &Manifest,
        id: &str,
        depth: usize,
    ) -> Result<Vec<Option<Arc<Used>>>, String> {
        match &manifest.runs {
            Runs::Node(_) | Runs::Container(_) => Ok(Vec::new()),
            Runs::Composite(composite) => {
                self.steps(&composite.steps, &format!("{id}-"), depth + 1)
                    .await
            }
        }
    }

    async fn repository(
        &mut self,
        reference: &Reference,
        id: &str,
        depth: usize,
    ) -> Result<Used, String> {
        let cannot = |reason: String| cannot_use(reference, &reason);
        if depth >= DEPTH {
            return Err(cannot(format!("actions are nested more than {DEPTH} deep")));
        }
        let name = reference.to_string();
        let action = match self.fetched.get(&name) {
            Some(action) => action.clone(),
            None => {
                let action = fetch(reference, self.github, &self.scratch)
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
        let steps = self.composed(&action.manifest, id, depth).await?;
        Ok(Used {
            uses: Uses::Repository(reference.clone()),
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
