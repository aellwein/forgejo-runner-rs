//! The layout of the directory of a running job, on the host or in its container.

use std::{
    io,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};

use crate::{
    job::{environment::Environment, files::StepFiles},
    workflow::Env,
};

pub(super) struct Directories {
    root: PathBuf,
}

impl Directories {
    /// Creates the directory with the workspace and the file of the event in it.
    pub(super) async fn create(
        root: PathBuf,
        event: &Value,
        environment: &Environment,
    ) -> io::Result<Self> {
        let directories = Self { root };
        let (workspace, temp) = (directories.workspace(), directories.temp());
        environment
            .create_directories(&directories.root, &[&workspace, &temp])
            .await?;
        environment
            .write(&directories.event(), &event.to_string())
            .await?;
        Ok(directories)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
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

    /// Where the action of the step `index` is unpacked.
    pub(super) fn action(&self, index: usize) -> PathBuf {
        self.root.join("actions").join(index.to_string())
    }

    /// Where the script of the step `index` is written.
    pub(super) fn script(&self, index: usize) -> PathBuf {
        self.root.join(format!("step-{index}"))
    }

    pub(super) fn files(&self, index: usize) -> StepFiles {
        StepFiles::new(&self.root, index)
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
        let tools = self.root.join("tool-cache").display().to_string();
        env.insert("RUNNER_TOOL_CACHE".to_owned(), tools);
        let arch = contexts.get("runner").and_then(|runner| runner.get("arch"));
        if let Some(arch) = arch.and_then(Value::as_str) {
            env.insert("RUNNER_ARCH".to_owned(), arch.to_owned());
        }
    }
}
