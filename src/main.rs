use std::{env, io};

use anyhow::{Context, Result};
use forgejo_runner::{client::Client, config::Config, proto::runner::DeclareRequest};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(io::stderr)
        .init();

    let config = Config::load(|name| env::var(name).ok()).context("invalid configuration")?;
    if !config.url.is_encrypted() {
        warn!("the server URL uses http, so the runner token is sent unencrypted");
    }

    let client = Client::new(&config)?;
    let request = DeclareRequest {
        version: env!("CARGO_PKG_VERSION").to_owned(),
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
    warn!("running jobs is not implemented yet, so no task is fetched");
    Ok(())
}
