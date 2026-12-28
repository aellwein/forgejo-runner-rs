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
    action::{self, Action, ActionError, Credentials, Manifest, Reference},
    job::{directories::Directories, environment::Environment, environment::describe},
    workflow::{Job, Run},
};

/// The action of a step, where the step can run it.
pub(super) struct Used {
    pub(super) reference: Reference,
    pub(super) manifest: Manifest,
    pub(super) directory: PathBuf,
}

/// Interrupts a fetch that is no longer waited for.
struct Interrupt(Arc<AtomicBool>);

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Fetches and unpacks the action of every step that uses one, in the order of the steps.
/// `scratch` is where a repository is kept while it is fetched.
///
/// An error tells why the job cannot run.
pub(super) async fn prepare(
    job: &Job,
    github: &Map<String, Value>,
    scratch: &Path,
    directories: &Directories,
    environment: &Environment,
) -> Result<Vec<Option<Used>>, String> {
    let mut fetched: HashMap<String, Action> = HashMap::new();
    let mut used = Vec::new();
    for (index, step) in job.steps.iter().enumerate() {
        let Run::Action { reference, .. } = &step.run else {
            used.push(None);
            continue;
        };
        let cannot = |reason: String| format!("Cannot use the action {reference}: {reason}.");
        let name = reference.to_string();
        let action = match fetched.get(&name) {
            Some(action) => action.clone(),
            None => {
                let action = fetch(reference, github, scratch)
                    .await
                    .map_err(|error| cannot(describe(&error)))?;
                fetched.insert(name, action.clone());
                action
            }
        };
        let directory = directories.action(index);
        environment
            .unpack(&directory, action.files)
            .await
            .map_err(|error| cannot(describe(&error)))?;
        used.push(Some(Used {
            reference: reference.clone(),
            manifest: action.manifest,
            directory: directory.join(&reference.path),
        }));
    }
    Ok(used)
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
