// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    env, io,
    process::{self, ExitCode},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use forgejo_runner::{
    cache::{Cache, RunsOn},
    client::Client,
    config::Config,
    init,
    job::Settings,
    label::Backend,
    poll::Poller,
    proto::runner::DeclareRequest,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set by the build script.
const COMMIT: &str = env!("FORGEJO_RUNNER_COMMIT");

fn main() -> Result<ExitCode> {
    if let Some(argument) = env::args_os().nth(1) {
        ensure!(
            argument == "--version",
            "unknown argument {argument:?}: the runner is configured by environment variables, and \
             takes --version only"
        );
        println!("forgejo-runner {VERSION} ({COMMIT})");
        return Ok(ExitCode::SUCCESS);
    }
    if process::id() == 1 {
        let code = init::run().context("cannot run as the first process")?;
        return Ok(ExitCode::from(code));
    }
    serve()?;
    Ok(ExitCode::SUCCESS)
}

/// Declares the runner and runs the tasks of the server until it is told to stop.
#[tokio::main]
async fn serve() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(io::stderr)
        .init();
    info!(
        version = VERSION,
        commit = COMMIT,
        "forgejo-runner-rs starts"
    );

    // A variable that is not Unicode is left out, as it is where the others are read.
    let variables = env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    let config = Config::load(|name| env::var(name).ok())
        .and_then(|config| config.with_job_env(variables))
        .context("invalid configuration")?;
    if !config.url.is_encrypted() {
        warn!("the server URL uses http, so the runner token is sent unencrypted");
    }

    let client = Client::new(&config)?;
    let request = DeclareRequest {
        version: VERSION.to_owned(),
        labels: config
            .labels
            .iter()
            .map(|label| label.name.clone())
            .collect(),
    };
    let runner = client
        .declare(&request)
        .await
        .context("cannot declare the runner")?
        .runner
        .unwrap_or_default();

    info!(name = runner.name, labels = ?runner.labels, "runner declared");

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (shutdown, shutdown_requested) = watch::channel(false);
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        info!("stopping: no more tasks are fetched");
        // Fails only if the poller is gone already.
        let _ = shutdown.send(true);
    });
    let needs_engine = config
        .labels
        .iter()
        .any(|label| matches!(label.backend, Backend::Container { .. }));
    if needs_engine && let Err(error) = config.engine.ping().await {
        // It may come up later, and jobs on the host do not need it.
        warn!(error = %error, "the container engine is not there");
    }
    if config.engine.is_exposed() {
        warn!(
            "the container engine is reached without TLS, so that anything on this machine can use it"
        );
    }
    let runs_on = if needs_engine {
        RunsOn::Container
    } else {
        RunsOn::Host
    };
    let cache = Cache::optional(config.cache.as_ref(), runs_on).await;
    let settings = Settings {
        cache,
        server: config.url.clone(),
        labels: config.labels,
        work_dir: config.work_dir,
        timeout: config.timeout,
        job_env: config.job_env,
        valid_volumes: config.valid_volumes,
        report_interval: Duration::from_secs(1),
        engine: config.engine,
        runner: config.uuid,
    };
    Poller::new(client, config.fetch_interval, settings)
        .with_capacity(config.capacity)
        .with_shutdown_timeout(config.shutdown_timeout)
        .run(shutdown_requested)
        .await;
    Ok(())
}
