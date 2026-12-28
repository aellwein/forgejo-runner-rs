//! The directory of a running job, which only the runner can open, and what is in it.

use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::{fs, fs::DirBuilder};

use serde_json::{Map, Value};

use crate::{job::files::StepFiles, workflow::Env};

pub(super) struct Directories {
    root: PathBuf,
}

impl Directories {
    /// Creates an empty directory with the workspace and the file of the event in it.
    pub(super) async fn create(root: PathBuf, event: &Value) -> io::Result<Self> {
        match fs::remove_dir_all(&root).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let directories = Self { root };
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(directories.workspace()).await?;
        builder.create(directories.temp()).await?;
        fs::write(directories.event(), event.to_string()).await?;
        Ok(directories)
    }

    pub(super) async fn remove(&self) -> io::Result<()> {
        fs::remove_dir_all(&self.root).await
    }

    pub(super) fn workspace(&self) -> PathBuf {
        self.root.join("workspace")
    }

    fn temp(&self) -> PathBuf {
        self.root.join("temp")
    }

    fn event(&self) -> PathBuf {
        self.root.join("event.json")
    }

    /// Where the script of the step `index` is written.
    pub(super) fn script(&self, index: usize) -> PathBuf {
        self.root.join(format!("step-{index}"))
    }

    pub(super) fn files(&self, index: usize) -> StepFiles {
        StepFiles::new(Path::new(&self.root), index)
    }

    /// Tells the steps and the expressions where things are.
    pub(super) fn describe(&self, contexts: &mut Map<String, Value>, env: &mut Env) {
        let workspace = self.workspace().display().to_string();
        let temp = self.temp().display().to_string();
        let event = self.event().display().to_string();
        for name in ["github", "forgejo"] {
            if let Some(Value::Object(context)) = contexts.get_mut(name) {
                context.insert("workspace".to_owned(), workspace.clone().into());
                context.insert("event_path".to_owned(), event.clone().into());
            }
        }
        if let Some(Value::Object(runner)) = contexts.get_mut("runner") {
            runner.insert("temp".to_owned(), temp.clone().into());
        }
        env.insert("GITHUB_WORKSPACE".to_owned(), workspace);
        env.insert("GITHUB_EVENT_PATH".to_owned(), event);
        env.insert("RUNNER_TEMP".to_owned(), temp);
        env.insert("RUNNER_OS".to_owned(), "Linux".to_owned());
    }
}
