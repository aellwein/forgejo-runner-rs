// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs a step in a container of the image of its action, which sees the directory of the job.

use std::io;

use tokio::{sync::oneshot, time};
use tracing::warn;

use crate::{
    engine::{Engine, EngineError, Share, Spec},
    job::{
        Limits, Place,
        environment::{Container, Control, Environment, Running, describe},
        meanwhile,
        script::{self, End, Script},
    },
    report::{Outcome, Reporter},
    workflow::Env,
};

/// The container of one program of a Docker action.
pub(super) struct Action<'a> {
    /// The place of the step, which names the container.
    pub(super) id: &'a str,
    pub(super) image: &'a str,
    pub(super) entrypoint: Option<&'a str>,
    pub(super) arguments: &'a [String],
    pub(super) env: Env,
}

/// Creates and starts the container, and returns its output and what waits for it.
async fn start(
    engine: &Engine,
    name: &str,
    action: &Action<'_>,
    place: &Place,
) -> Result<Running, EngineError> {
    Container::image(engine, action.image, None).await?;
    let root = place.directories.root().display().to_string();
    let workspace = place.directories.workspace().display().to_string();
    let entrypoint = action.entrypoint.map(|entrypoint| [entrypoint.to_owned()]);
    let mut env = action.env.clone();
    // The image has a `PATH` of its own, and that of the job means nothing in it.
    env.remove("PATH");
    let spec = Spec {
        image: action.image,
        entrypoint: entrypoint.as_ref().map(<[String; 1]>::as_slice),
        arguments: action.arguments,
        env: &env,
        directory: Some(&workspace),
        share: match &place.environment {
            Environment::Host => Share::Bind(&root),
            Environment::Container(container) => Share::Container(container.id()),
        },
    };
    // A runner that was killed may have left it.
    engine.remove(name).await?;
    let id = engine.create(name, &spec, None).await?;
    engine.start(&id).await?;
    let output = engine.logs(&id).await?;

    // A task of its own, so that waiting can be interrupted at any time.
    let (sender, succeeded) = oneshot::channel();
    let (waiter, waited) = (engine.clone(), id.clone());
    tokio::spawn(async move {
        let code = waiter.wait(&waited).await;
        let code = code.map(|code| code == 0);
        // Nobody waits any more for a container that was stopped.
        let _ = sender.send(code.map_err(|error| io::Error::other(describe(&error))));
    });
    Ok(Running {
        output,
        control: Control::Action {
            succeeded,
            engine: engine.clone(),
            container: id,
        },
    })
}

/// Runs `action` to its end as `script` says, and removes its container.
pub(super) async fn run(
    action: Action<'_>,
    script: Script,
    place: &Place,
    finished: &mut Vec<Control>,
    saved: &mut Env,
    reporter: &mut Reporter<'_>,
) -> io::Result<End> {
    let name = format!("{}-step-{}", place.name, action.id);
    let limits = Limits {
        deadline: script.deadline,
        report_interval: script.report_interval,
    };
    let starting = start(&place.engine, &name, &action, place);
    // Pulling the image can take long.
    let started = if script.cancellable {
        meanwhile(starting, limits, "starting the container", reporter).await
    } else {
        let bounded = time::timeout_at(script.deadline, starting).await;
        bounded.map_err(|_| Outcome::Failure)
    };
    let end = match started {
        Ok(Ok(running)) => script::run(script, running, finished, saved, reporter).await,
        Ok(Err(error)) => Err(io::Error::other(describe(&error))),
        Err(Outcome::Cancelled) => Ok(End::Cancelled),
        Err(_) => Ok(End::TimedOut),
    };
    if let Err(error) = place.engine.remove(&name).await {
        warn!(error = %describe(&error), "cannot remove the container of the action");
    }
    end
}
