// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Being the first process, as in a container without an init.
//!
//! The first process inherits every process whose parent ends before it, and has to wait for
//! them, or they stay as zombies. Waiting for any child would take away the exit statuses that
//! the runner waits for itself, so the runner runs as a child of a first process that does
//! nothing but that and pass signals on.

use std::{env, io, process::Command};

use rustix::process::{Pid, Signal, WaitOptions, WaitStatus, kill_process, wait};
use tokio::{
    runtime::Builder,
    signal::unix::{SignalKind, signal},
};

/// Runs this program again with the same arguments and environment, and returns its exit code
/// once it has ended.
///
/// # Errors
///
/// Fails if the program cannot be started or waited for.
pub fn run() -> io::Result<u8> {
    let mut command = Command::new(env::current_exe()?);
    command.args(env::args_os().skip(1));
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(supervise(command))
}

/// Runs `command` to its end. Until then every child of this process that ends is waited for,
/// and `SIGTERM`, `SIGINT`, `SIGHUP` and `SIGQUIT` are passed on to the command.
///
/// Nothing else in this process may wait for children of its own meanwhile.
///
/// # Errors
///
/// Fails if the command cannot be started or waited for.
pub async fn supervise(mut command: Command) -> io::Result<u8> {
    // Listening starts first, so that nothing that happens after the start is missed.
    let mut ended = signal(SignalKind::child())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut quit = signal(SignalKind::quit())?;

    let child = Pid::from_child(&command.spawn()?);
    loop {
        if let Some(code) = reap(child)? {
            return Ok(code);
        }
        let received = tokio::select! {
            _ = ended.recv() => continue,
            _ = terminate.recv() => Signal::TERM,
            _ = interrupt.recv() => Signal::INT,
            _ = hangup.recv() => Signal::HUP,
            _ = quit.recv() => Signal::QUIT,
        };
        // Fails only if the child has ended, which the next round finds.
        let _ = kill_process(child, received);
    }
}

/// Waits for every child that has ended. Returns the exit code of `child` if it is one of them.
fn reap(child: Pid) -> io::Result<Option<u8>> {
    while let Some((pid, status)) = wait(WaitOptions::NOHANG)? {
        if pid == child {
            return Ok(Some(exit_code(status)));
        }
    }
    Ok(None)
}

/// Like a shell: a process that a signal ended has 128 plus the number of the signal.
fn exit_code(status: WaitStatus) -> u8 {
    status
        .exit_status()
        .or_else(|| status.terminating_signal().map(|signal| 128 + signal))
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}
