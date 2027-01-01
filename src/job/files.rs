// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files through which a step talks to the runner.

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::{commands::parse_env, job::environment::Environment, workflow::Env};

pub(super) struct StepFiles {
    env: PathBuf,
    output: PathBuf,
    path: PathBuf,
    state: PathBuf,
    summary: PathBuf,
}

/// What a step wrote into its files.
pub(super) struct Written {
    pub(super) env: Vec<(String, String)>,
    pub(super) outputs: Env,
    /// Directories to add to `PATH`, in the order they were written.
    pub(super) paths: Vec<String>,
    /// What an action keeps for its other programs.
    pub(super) state: Env,
}

impl StepFiles {
    pub(super) fn new(directory: &Path, id: &str) -> Self {
        let file = |name: &str| directory.join(format!("{name}-{id}"));
        Self {
            env: file("env"),
            output: file("output"),
            path: file("path"),
            state: file("state"),
            summary: file("summary"),
        }
    }

    /// Creates the files and names them in `env`.
    pub(super) async fn create(&self, env: &mut Env, environment: &Environment) -> io::Result<()> {
        for (name, path) in [
            ("ENV", &self.env),
            ("OUTPUT", &self.output),
            ("PATH", &self.path),
            ("STATE", &self.state),
            ("STEP_SUMMARY", &self.summary),
        ] {
            environment.create_file(path).await?;
            for prefix in ["GITHUB", "FORGEJO"] {
                env.insert(format!("{prefix}_{name}"), path.display().to_string());
            }
        }
        Ok(())
    }

    /// The summary that the step wrote, empty if it removed the file.
    pub(super) async fn read_summary(&self, environment: &Environment) -> io::Result<String> {
        environment.read(&self.summary).await
    }

    pub(super) async fn read(&self, environment: &Environment) -> io::Result<Written> {
        let parse = |text: String| parse_env(&text).map_err(io::Error::other);
        let env = parse(environment.read(&self.env).await?)?;
        let outputs = parse(environment.read(&self.output).await?)?;
        let paths = environment.read(&self.path).await?;
        let state = parse(environment.read(&self.state).await?)?;
        Ok(Written {
            state: state.into_iter().collect(),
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
