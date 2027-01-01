// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs one task: prepares its job and its directory, runs the steps and sets the outputs.

mod actions;
mod composite;
mod container;
mod directories;
mod docker;
mod environment;
mod extras;
mod files;
mod hashing;
mod options;
mod outputs;
mod prepare;
mod program;
mod script;
mod services;
mod state;
mod steps;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::{Map, Value, json};
use tokio::{
    sync::mpsc,
    time::{self, Instant, MissedTickBehavior},
};
use tracing::warn;
use uuid::Uuid;

use self::{
    actions::{Bring, Used},
    directories::Directories,
    environment::{Boxed, Container, Environment, describe},
    extras::Granted,
    services::Services,
    state::State,
};
use crate::{
    cache::{self, Cache},
    config::ServerUrl,
    context,
    engine::Engine,
    expression::{Scope, Status},
    label::{Backend, Label},
    proto::runner::Task,
    report::{Outcome, Reporter},
    volumes::AllowedVolumes,
    workflow::{Env, Job},
};

/// How long to wait for the engine to remove a container that did not start.
const CLEANUP: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Settings {
    pub labels: Vec<Label>,
    /// The cache that jobs may use.
    pub cache: Option<Cache>,
    /// The instance of the runner, whose services steps use.
    pub server: ServerUrl,
    /// Holds a directory for each running task.
    pub work_dir: PathBuf,
    /// The longest a job may run.
    pub timeout: Duration,
    /// The variables that every job gets. Those of the runner and of the workflow override them.
    pub job_env: Env,
    /// What the containers of workflows may mount.
    pub valid_volumes: AllowedVolumes,
    /// How often the log and the state of a running task are sent.
    pub report_interval: Duration,
    /// The socket of the container engine.
    pub engine: Engine,
    /// Tells the containers of this runner from those of others that share the engine.
    pub runner: Uuid,
}

/// Runs `task` and writes its log and the state of its steps to `reporter`. Tasks that run at
/// the same time have different `slot`s.
///
/// The task holds secrets, so it must not be logged as a whole.
pub async fn run(
    task: &Task,
    settings: &Settings,
    slot: usize,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let github = context::github(task);
    for secret in context::secrets_of(task, &github) {
        reporter.mask(secret);
    }
    let text = |name: &str| github.get(name).and_then(Value::as_str);
    reporter.log(format!(
        "forgejo-runner-rs {} received job {:?} of {}",
        env!("CARGO_PKG_VERSION"),
        text("job").unwrap_or("unknown"),
        text("repository").unwrap_or("an unknown repository"),
    ));

    let mut contexts = context::of_task(task, &github);
    let (job, backend) = match prepare::job(task, &settings.labels, &mut contexts) {
        Ok(Some(prepared)) => prepared,
        Ok(None) => {
            reporter.log("The condition of the job is false, so it is skipped.");
            return Outcome::Skipped;
        }
        Err(problem) => {
            reporter.log(problem);
            return Outcome::Failure;
        }
    };

    // Names the containers of the job, of which a runner that was killed may have left some.
    let name = format!("forgejo-runner-rs-{}-task-{}", settings.runner, task.id);
    let scope = Scope {
        contexts: &contexts,
        status: Status::Success,
        hashes: None,
    };
    // Starting a container and fetching actions are part of the job, so the time limit covers
    // them.
    let limit = job.timeout.as_ref().map(|limit| limit.limit(&scope));
    let timeout = match limit.transpose() {
        Ok(limit) => limit
            .flatten()
            .map_or(settings.timeout, |limit| limit.min(settings.timeout)),
        Err(problem) => {
            reporter.log(format!("Cannot run this job: {problem}."));
            return Outcome::Failure;
        }
    };
    let limits = Limits {
        deadline: Instant::now() + timeout,
        report_interval: settings.report_interval,
    };
    let allowed = &settings.valid_volumes;
    let container::Chosen {
        backend,
        env: container_env,
        granted,
    } = match container::choose(job.container.as_ref(), backend, &scope, allowed) {
        Ok(chosen) => chosen,
        Err(problem) => {
            reporter.log(format!("Cannot run this job: {problem}."));
            return Outcome::Failure;
        }
    };
    let engine = settings.engine.clone();
    let services = match Services::new(engine, &name, &job.services, &scope, allowed) {
        Ok(services) => services,
        Err(problem) => {
            reporter.log(format!("Cannot run this job: {problem}."));
            return Outcome::Failure;
        }
    };
    for note in granted.notes.iter().chain(services.notes()) {
        reporter.log(note.as_str());
    }
    let outcome = match start_services(&services, limits, reporter).await {
        Ok(running) => {
            contexts.insert("job".to_owned(), json!({ "services": running }));
            let facts = Facts {
                task,
                github: &github,
                name: &name,
                network: services.network(),
                env: &container_env,
                granted: &granted,
                slot,
            };
            run_with_services(settings, limits, &job, backend, facts, contexts, reporter).await
        }
        Err(outcome) => outcome,
    };
    services.stop().await;
    outcome
}

/// Starts the services of a job, which may have to be waited for.
async fn start_services(
    services: &Services,
    limits: Limits,
    reporter: &mut Reporter<'_>,
) -> Result<Value, Outcome> {
    if services.network().is_none() {
        return Ok(json!({}));
    }
    reporter.log("Starting the services");
    let (said, mut progress) = mpsc::channel(PROGRESS);
    let waiting = Waiting::for_the_job("starting the services");
    let started = follow(
        services.start(&said),
        &mut progress,
        limits,
        waiting,
        reporter,
    )
    .await?;
    started.map_err(|problem| {
        reporter.log(problem);
        Outcome::Failure
    })
}

/// What is known of a job whose services run.
#[derive(Clone, Copy)]
struct Facts<'a> {
    task: &'a Task,
    github: &'a Map<String, Value>,
    /// Starts the names of the containers of the job.
    name: &'a str,
    /// Where the services are.
    network: Option<&'a str>,
    /// The environment of the container of the job.
    env: &'a Env,
    /// What else that container gets.
    granted: &'a Granted,
    slot: usize,
}

/// Runs the steps of a job in its container or on the host.
async fn run_with_services(
    settings: &Settings,
    limits: Limits,
    job: &Job,
    backend: Backend,
    facts: Facts<'_>,
    mut contexts: Map<String, Value>,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    let Facts {
        task,
        github,
        name,
        network,
        env,
        granted,
        slot,
    } = facts;
    let runs_on = match backend {
        Backend::Host => cache::RunsOn::Host,
        Backend::Container { .. } => cache::RunsOn::Container,
    };
    let (environment, root) = match backend {
        Backend::Host => (
            Environment::Host,
            settings.work_dir.join(task.id.to_string()),
        ),
        Backend::Container { image, platform } => {
            let root = PathBuf::from(format!("/tmp/forgejo-runner/{}", task.id));
            let platform = platform.as_deref();
            let wanted = Boxed {
                name,
                root: &root,
                image: &image,
                platform,
                network,
                env,
                granted,
            };
            match start_container(settings, limits, wanted, reporter).await {
                Ok(container) => {
                    let container_context = json!({ "id": container.id(), "network": network });
                    contexts.entry("job").or_insert_with(|| json!({}))["container"] =
                        container_context;
                    (Environment::Container(container), root)
                }
                Err(outcome) => return outcome,
            }
        }
    };
    let event = github.get("event").unwrap_or(&Value::Null);
    let directories = match Directories::create(root.clone(), event, &environment).await {
        Ok(directories) => directories,
        Err(error) => {
            reporter.log(format!("Cannot create the workspace: {error}"));
            remove(&environment, &root, task.id).await;
            return Outcome::Failure;
        }
    };
    let place = Place {
        environment,
        directories,
        engine: settings.engine.clone(),
        name: name.to_owned(),
        images: images_of(settings.runner, slot),
    };
    let mut env = settings.job_env.clone();
    env.extend(context::default_env(github));
    env.extend(context::service_env(github, &settings.server));
    // The job has its access to the cache for as long as this is held.
    let lease = settings
        .cache
        .as_ref()
        .zip(cache::Scope::of(github))
        .and_then(|(cache, scope)| cache.lease(scope, runs_on));
    if let Some(lease) = &lease {
        reporter.mask(lease.token());
        env.insert("ACTIONS_CACHE_URL".to_owned(), lease.url().to_owned());
    }
    reporter.plan(job.steps.len());
    let scratch = settings
        .work_dir
        .join(format!("{}-fetch-{}", settings.runner, task.id));
    let mut bring = Bring::new(github, scratch, &place.directories, &place.environment);
    let actions = bring_actions(limits, job, &mut bring, reporter).await;
    let outcome = match actions {
        Ok(actions) => {
            let actions = (actions.as_slice(), bring);
            execute(limits, job, &place, actions, contexts, env, reporter).await
        }
        Err(outcome) => outcome,
    };
    remove(&place.environment, place.directories.root(), task.id).await;
    outcome
}

/// The repository of the images that are built for the jobs of a slot. Tags are named after
/// actions, so jobs that run at the same time must not share one.
fn images_of(runner: Uuid, slot: usize) -> String {
    match slot {
        0 => format!("forgejo-runner-rs-{runner}"),
        _ => format!("forgejo-runner-rs-{runner}-{slot}"),
    }
}

/// Where a job runs, and its directory there.
struct Place {
    environment: Environment,
    directories: Directories,
    /// Runs the containers of actions.
    engine: Engine,
    /// Starts the names of the containers of the job.
    name: String,
    /// The repository of the images that the runner builds.
    images: String,
}

async fn remove(environment: &Environment, root: &Path, task: i64) {
    if let Err(error) = environment.remove(root).await {
        warn!(task, %error, "cannot remove the workspace");
    }
}

/// How many lines of the progress of some work may wait for the log.
const PROGRESS: usize = 64;

/// What is waited for.
#[derive(Clone, Copy)]
struct Waiting {
    /// What it is doing, should its time run out.
    what: &'static str,
    /// Whether a cancellation of the job ends it.
    cancellable: bool,
}

impl Waiting {
    fn for_the_job(what: &'static str) -> Self {
        Self {
            what,
            cancellable: true,
        }
    }
}

/// Waits for work that can take long and says nothing until it is done, such as fetching actions.
async fn meanwhile<T>(
    work: impl Future<Output = T>,
    limits: Limits,
    what: &'static str,
    reporter: &mut Reporter<'_>,
) -> Result<T, Outcome> {
    let (_, mut silent) = mpsc::channel(1);
    let waiting = Waiting::for_the_job(what);
    follow(work, &mut silent, limits, waiting, reporter).await
}

/// Waits for something that can take long, such as pulling an image, and logs what it `said` as it
/// comes. The task is reported meanwhile, and can be cancelled or run out of time.
async fn follow<T>(
    work: impl Future<Output = T>,
    said: &mut mpsc::Receiver<String>,
    limits: Limits,
    waiting: Waiting,
    reporter: &mut Reporter<'_>,
) -> Result<T, Outcome> {
    tokio::pin!(work);
    let limit = time::sleep_until(limits.deadline);
    tokio::pin!(limit);
    let mut ticks = time::interval(limits.report_interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let ended = loop {
        tokio::select! {
            Some(line) = said.recv() => reporter.log(line),
            done = &mut work => break Ok(done),
            () = &mut limit => break Err(Outcome::Failure),
            _ = ticks.tick() => if matches!(reporter.sync().await, Ok(true)) && waiting.cancellable {
                break Err(Outcome::Cancelled);
            }
        }
    };
    while let Ok(line) = said.try_recv() {
        reporter.log(line);
    }
    match ended {
        Err(Outcome::Cancelled) => reporter.log("The job was cancelled."),
        Err(_) => reporter.log(format!("Timed out while {}.", waiting.what)),
        Ok(_) => {}
    }
    ended
}

/// Starts the container of a job.
async fn start_container(
    settings: &Settings,
    limits: Limits,
    wanted: Boxed<'_>,
    reporter: &mut Reporter<'_>,
) -> Result<Container, Outcome> {
    let Boxed {
        name,
        image,
        platform,
        granted,
        ..
    } = wanted;
    reporter.log(format!("Starting a container from {image}"));
    let engine = settings.engine.clone();
    let (said, mut progress) = mpsc::channel(PROGRESS);
    let start = async {
        let credentials = granted.credentials.as_ref();
        Container::image(&engine, image, platform, credentials, Some(&said)).await?;
        Container::start(engine.clone(), wanted).await
    };
    let waiting = Waiting::for_the_job("starting the container");
    let outcome = match follow(start, &mut progress, limits, waiting, reporter).await {
        Ok(Ok(container)) => return Ok(container),
        Ok(Err(error)) => {
            reporter.log(format!("Cannot start the container: {}", describe(&error)));
            Outcome::Failure
        }
        Err(outcome) => outcome,
    };
    // It may have been created before something went wrong. An engine that does not answer must
    // not delay the report, and the next job of this name removes what is left.
    match time::timeout(CLEANUP, engine.remove(name)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(error = %describe(&error), "cannot remove the container"),
        Err(_) => warn!("timed out while removing the container"),
    }
    Err(outcome)
}

/// How long the job may still take, and how often it is reported meanwhile.
#[derive(Clone, Copy)]
struct Limits {
    deadline: Instant,
    report_interval: Duration,
}

/// Brings the actions of repositories that the steps of the job use.
async fn bring_actions(
    limits: Limits,
    job: &Job,
    bring: &mut Bring<'_>,
    reporter: &mut Reporter<'_>,
) -> Result<Vec<Option<Arc<Used>>>, Outcome> {
    let actions = bring.steps(&job.steps, "", 0);
    meanwhile(actions, limits, "fetching actions", reporter)
        .await?
        .map_err(|problem| {
            reporter.log(problem);
            Outcome::Failure
        })
}

/// Runs a job that has its directory and its actions.
async fn execute(
    limits: Limits,
    job: &Job,
    place: &Place,
    (actions, bring): (&[Option<Arc<Used>>], Bring<'_>),
    mut contexts: Map<String, Value>,
    mut env: Env,
    reporter: &mut Reporter<'_>,
) -> Outcome {
    place.directories.describe(&mut contexts, &mut env);
    let mut state = match State::new(contexts, env, place.environment.path(), job) {
        Ok(state) => state,
        Err(error) => {
            reporter.log(format!("Cannot set the environment of the job: {error}."));
            return Outcome::Failure;
        }
    };
    let outcome = steps::run(limits, job, actions, bring, place, &mut state, reporter).await;
    outputs::set(job, &state.after_the_steps(), reporter);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_each_slot_images_of_its_own() {
        let runner = Uuid::nil();
        let first = images_of(runner, 0);
        assert_eq!(first, format!("forgejo-runner-rs-{runner}"));
        assert_eq!(images_of(runner, 2), format!("{first}-2"));
    }
}
