// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs a step in a container of the image of its action, which sees the directory of the job.

use std::io;

use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::{
    engine::{Build, Building, Engine, EngineError, Share, Spec},
    job::{
        Limits, PROGRESS, Place, Waiting,
        environment::{Container, Control, Environment, Running, describe},
        follow,
        program::Picture,
        script::{self, End, Script},
    },
    report::{Outcome, Reporter},
    workflow::Env,
};

/// The container of one program of a Docker action.
pub(super) struct Action<'a> {
    /// The place of the step, which names the container.
    pub(super) id: &'a str,
    pub(super) image: &'a Picture,
    pub(super) entrypoint: Option<&'a str>,
    pub(super) arguments: &'a [String],
    pub(super) env: Env,
}

/// Creates and starts the container, and returns its output and what waits for it.
async fn start(
    engine: &Engine,
    name: &str,
    image: &str,
    action: &Action<'_>,
    place: &Place,
    said: &mpsc::Sender<String>,
) -> Result<Running, EngineError> {
    Container::image(engine, image, None, None, Some(said)).await?;
    let root = place.directories.root().display().to_string();
    let workspace = place.directories.workspace().display().to_string();
    let entrypoint = action.entrypoint.map(|entrypoint| [entrypoint.to_owned()]);
    let mut env = action.env.clone();
    // The image has a `PATH` of its own, and that of the job means nothing in it.
    env.remove("PATH");
    let spec = Spec {
        image,
        entrypoint: entrypoint.as_ref().map(<[String; 1]>::as_slice),
        arguments: action.arguments,
        env: &env,
        directory: Some(&workspace),
        share: match &place.environment {
            Environment::Host => Share::Bind(&root),
            Environment::Container(container) => Share::Container(container.id()),
        },
        network: None,
        ports: &[],
        health: None,
        extras: None,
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

/// The tag of the image of `action`: one for each, so that the engine keeps no more than it needs
/// to build it again quickly.
fn tag(images: &str, action: &str) -> String {
    let name: String = action
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '-' => c,
            _ => '_',
        })
        .collect();
    // A tag is at most 128 characters long and does not start with a dot.
    let kept = &name[name.len().saturating_sub(126)..];
    format!("{images}:a-{kept}")
}

/// Builds the image of an action, which is logged and takes of the time of the step.
async fn build(
    script: Script,
    build: Build,
    place: &Place,
    finished: &mut Vec<Control>,
    reporter: &mut Reporter<'_>,
) -> io::Result<End> {
    let Building { output, succeeded } = place.engine.build(build);
    let running = Running {
        output,
        control: Control::Build(succeeded),
    };
    // What a build writes is not for the action to keep.
    let mut ignored = Env::new();
    script::run(script, running, finished, &mut ignored, reporter).await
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
    let image = match action.image {
        Picture::Ready(image) => image.clone(),
        Picture::Built {
            directory,
            dockerfile,
            action: named,
        } => {
            let tag = tag(&place.images, named);
            let wanted = Build {
                tag: tag.clone(),
                dockerfile: dockerfile.clone(),
                context: place.environment.pack(directory).await?,
            };
            match build(script, wanted, place, finished, reporter).await? {
                End::Succeeded => tag,
                end => return Ok(end),
            }
        }
    };
    let name = format!("{}-step-{}", place.name, action.id);
    let limits = Limits {
        deadline: script.deadline,
        report_interval: script.report_interval,
    };
    let (said, mut progress) = mpsc::channel(PROGRESS);
    let starting = start(&place.engine, &name, &image, &action, place, &said);
    // Pulling the image can take long.
    let waiting = Waiting {
        what: "starting the container",
        cancellable: script.cancellable,
    };
    let started = follow(starting, &mut progress, limits, waiting, reporter).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_an_image_after_its_action() {
        assert_eq!(tag("r", "tools/a@v1"), "r:a-tools_a_v1");
        assert_eq!(tag("r", "./x y"), "r:a-._x_y");
        assert_eq!(tag("r", &"x".repeat(500)).len(), "r:".len() + 128);
    }
}
