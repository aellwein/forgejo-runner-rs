// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs one program of a step, a script or the JavaScript of an action, and takes over what it
//! wrote.

use std::{
    mem,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use tokio::time::Instant;

use crate::{
    job::{
        Place,
        docker::{self, Action},
        environment::Control,
        script::{self, End, Script},
        state::State,
    },
    process::Program,
    report::{Outcome, Reporter},
    workflow::{Env, Shell},
};

/// The image of a Docker action.
pub(super) enum Picture {
    /// The engine has it or can pull it.
    Ready(String),
    /// It is built from a `Dockerfile` in the directory of the action.
    Built {
        directory: PathBuf,
        dockerfile: String,
        /// Names the image.
        action: String,
    },
}

pub(super) enum Code {
    Script {
        text: String,
        shell: Shell,
        working_directory: Option<String>,
    },
    /// The JavaScript file of an action.
    Node { file: PathBuf },
    /// The image of a Docker action.
    Container {
        image: Picture,
        entrypoint: Option<String>,
        arguments: Vec<String>,
    },
}

/// One program to run.
pub(super) struct Call {
    /// The place of the step among all steps, which names its files.
    pub(super) id: String,
    pub(super) code: Code,
    pub(super) env: Env,
    pub(super) limit: Instant,
    /// Whether a cancellation of the job stops it.
    pub(super) cancellable: bool,
}

impl Call {
    /// The place among the steps of the job of the step that this is, or is part of.
    fn step(&self) -> usize {
        let place = self.id.split('-').next().unwrap_or_default();
        place.parse().unwrap_or_default()
    }
}

/// Runs `call`. What is left running is kept by `finished`, what the action saves goes to `saved`, the environment to `state`. Returns what
/// the program came to and its outputs.
pub(super) async fn run(
    call: Call,
    place: &Place,
    report_interval: Duration,
    finished: &mut Vec<Control>,
    saved: &mut Env,
    state: &mut State,
    reporter: &mut Reporter<'_>,
) -> (Outcome, Env) {
    let started = SystemTime::now();
    let files = place.directories.files(&call.id);
    let step = call.step();
    let mut env = call.env;
    let workspace = place.directories.workspace();
    let end = async {
        let script_file;
        files.create(&mut env, &place.environment).await?;
        let script = Script {
            deadline: call.limit,
            cancellable: call.cancellable,
            report_interval,
        };
        let (program, directory) = match &call.code {
            Code::Script {
                text,
                shell,
                working_directory,
            } => {
                script_file = place.directories.script(&call.id, shell.extension());
                place
                    .environment
                    .write(&script_file, &shell.script(text))
                    .await?;
                let program = Program::Script {
                    shell,
                    file: &script_file,
                };
                let directory = match working_directory {
                    Some(directory) => workspace.join(directory),
                    None => workspace.clone(),
                };
                (program, directory)
            }
            Code::Node { file } => (Program::Node { file }, workspace.clone()),
            Code::Container {
                image,
                entrypoint,
                arguments,
            } => {
                let action = Action {
                    id: &call.id,
                    image,
                    entrypoint: entrypoint.as_deref(),
                    arguments,
                    env,
                };
                return docker::run(action, script, place, finished, saved, reporter).await;
            }
        };
        let running = place.environment.start(program, &directory, &env).await?;
        script::run(script, running, finished, saved, reporter).await
    }
    .await;

    let mut outcome = match end {
        Ok(End::Succeeded) => Outcome::Success,
        Ok(End::Failed) => Outcome::Failure,
        Ok(End::Cancelled) => {
            reporter.log("The job was cancelled.");
            Outcome::Cancelled
        }
        Ok(End::TimedOut) => {
            let after = started.elapsed().unwrap_or_default().as_secs();
            reporter.log(format!("Timed out after {after} seconds."));
            Outcome::Failure
        }
        Err(error) => {
            reporter.log(format!("Cannot run the step: {error}"));
            Outcome::Failure
        }
    };

    match files.read_summary(&place.environment).await {
        Ok(summary) if summary.is_empty() => {}
        Ok(summary) => reporter.summarize(step, &summary),
        // It does not change how the step ended.
        Err(error) => reporter.log(format!("Cannot read the summary of the step: {error}")),
    }

    let mut outputs = Env::new();
    match files.read(&place.environment).await {
        Ok(mut written) => {
            outputs = mem::take(&mut written.outputs);
            saved.append(&mut written.state);
            state.apply(written, reporter);
        }
        Err(error) => {
            reporter.log(format!("Cannot read what the step wrote: {error}"));
            if outcome == Outcome::Success {
                outcome = Outcome::Failure;
            }
        }
    }
    (outcome, outputs)
}
