// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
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
        environment::Control,
        script::{self, End, Script},
        state::State,
    },
    process::Program,
    report::{Outcome, Reporter},
    workflow::{Env, Shell},
};

pub(super) enum Code {
    Script {
        text: String,
        shell: Shell,
        working_directory: Option<String>,
    },
    /// The JavaScript file of an action.
    Node { file: PathBuf },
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
    let mut env = call.env;
    let workspace = place.directories.workspace();
    let script_file = place.directories.script(&call.id);
    let end = async {
        files.create(&mut env, &place.environment).await?;
        let (program, directory) = match &call.code {
            Code::Script {
                text,
                shell,
                working_directory,
            } => {
                place.environment.write(&script_file, text).await?;
                let program = Program::Script {
                    shell: *shell,
                    file: &script_file,
                };
                let directory = match working_directory {
                    Some(directory) => workspace.join(directory),
                    None => workspace.clone(),
                };
                (program, directory)
            }
            Code::Node { file } => (Program::Node { file }, workspace.clone()),
        };
        let script = Script {
            program,
            directory,
            env,
            deadline: call.limit,
            cancellable: call.cancellable,
            report_interval,
        };
        script::run(script, &place.environment, finished, saved, reporter).await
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
