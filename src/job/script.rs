//! Runs one script: streams its output to the log, and stops it when its time is up or the job
//! is cancelled.

use std::{io, path::PathBuf, time::Duration};

use tokio::time::{self, Instant, MissedTickBehavior};
use tracing::warn;

use crate::{
    commands::{Commands, Line},
    job::environment::{Control, Environment, Running},
    report::Reporter,
    workflow::{Env, Shell},
};

/// Something left running can keep the output of an ended script open. It is read until it has
/// been quiet for `QUIET`, but no longer than `DRAIN`.
const QUIET: Duration = Duration::from_millis(500);
const DRAIN: Duration = Duration::from_secs(5);

pub(super) struct Script {
    pub(super) shell: Shell,
    /// Where the text of the script is written.
    pub(super) file: PathBuf,
    pub(super) text: String,
    pub(super) directory: PathBuf,
    pub(super) env: Env,
    pub(super) deadline: Instant,
    /// Whether a cancellation of the job stops it.
    pub(super) cancellable: bool,
    pub(super) report_interval: Duration,
}

/// How a script ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

/// Runs `script`. What it leaves running is kept by `finished`.
pub(super) async fn run(
    script: Script,
    environment: &Environment,
    finished: &mut Vec<Control>,
    reporter: &mut Reporter<'_>,
) -> io::Result<End> {
    environment.write(&script.file, &script.text).await?;
    let Running {
        mut output,
        mut control,
    } = environment
        .start(script.shell, &script.file, &script.directory, &script.env)
        .await?;

    let mut commands = Commands::default();
    let mut ticks = time::interval(script.report_interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut status = None;
    let mut reading = true;
    let mut drain_end = script.deadline;
    // The deadline of the script while it runs, then the end of reading its output.
    let wake = time::sleep_until(script.deadline);
    tokio::pin!(wake);
    let stop = loop {
        if status.is_some() && !reading {
            break None;
        }
        tokio::select! {
            line = output.recv(), if reading => match line {
                Some(line) => {
                    log_line(line, &mut commands, reporter);
                    if status.is_some() {
                        wake.as_mut().reset(drain_end.min(Instant::now() + QUIET));
                    }
                }
                None => reading = false,
            },
            ended = control.wait(), if status.is_none() => {
                status = Some(ended?);
                drain_end = Instant::now() + DRAIN;
                wake.as_mut().reset(Instant::now() + QUIET);
            }
            () = &mut wake => break status.is_none().then_some(End::TimedOut),
            _ = ticks.tick() => match reporter.sync().await {
                Ok(true) if script.cancellable => break Some(End::Cancelled),
                Ok(_) => {}
                // The lines stay with the reporter, which tries again.
                Err(error) => warn!(%error, "cannot report the running task"),
            },
        }
    };
    if let Some(end) = stop {
        control.stop().await;
        // What the script wrote while it was stopping may still be on its way.
        let rest = async {
            while let Ok(Some(line)) = time::timeout(QUIET, output.recv()).await {
                log_line(line, &mut commands, reporter);
            }
        };
        // Nothing is lost that matters if something keeps writing for longer.
        let _ = time::timeout(DRAIN, rest).await;
        return Ok(end);
    }
    finished.push(control);
    Ok(if status == Some(true) {
        End::Succeeded
    } else {
        End::Failed
    })
}

/// Logs a line of output, or does what it says.
fn log_line(line: String, commands: &mut Commands, reporter: &mut Reporter<'_>) {
    match commands.read(&line) {
        Line::Keep => reporter.log(line),
        Line::Hide => {}
        Line::Mask(secret) => reporter.mask(&secret),
        Line::Ignored(command) => reporter.log(format!(
            "The command {command} is not supported; use the environment files."
        )),
    }
}
