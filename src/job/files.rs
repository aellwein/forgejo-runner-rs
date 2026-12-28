//! The files through which a step talks to the runner.

use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::fs;

use crate::{
    commands::{self, parse_env},
    workflow::Env,
};

pub(super) struct StepFiles {
    env: PathBuf,
    output: PathBuf,
    path: PathBuf,
}

/// What a step wrote into its files.
pub(super) struct Written {
    pub(super) env: Vec<(String, String)>,
    pub(super) outputs: Env,
    /// Directories to add to `PATH`, in the order they were written.
    pub(super) paths: Vec<String>,
}

impl StepFiles {
    pub(super) fn new(directory: &Path, index: usize) -> Self {
        let file = |name: &str| directory.join(format!("{name}-{index}"));
        Self {
            env: file("env"),
            output: file("output"),
            path: file("path"),
        }
    }

    /// Creates the files and names them in `env`.
    pub(super) async fn create(&self, env: &mut Env) -> io::Result<()> {
        for (name, path) in [
            ("ENV", &self.env),
            ("OUTPUT", &self.output),
            ("PATH", &self.path),
        ] {
            fs::write(path, "").await?;
            for prefix in ["GITHUB", "FORGEJO"] {
                env.insert(format!("{prefix}_{name}"), path.display().to_string());
            }
        }
        Ok(())
    }

    pub(super) async fn read(&self) -> io::Result<Written> {
        let parse = |text: String| parse_env(&text).map_err(io::Error::other);
        let env = parse(commands::read_file(&self.env).await?)?;
        let outputs = parse(commands::read_file(&self.output).await?)?;
        let paths = commands::read_file(&self.path).await?;
        Ok(Written {
            env,
            outputs: outputs.into_iter().collect(),
            paths: paths
                .lines()
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }
}
