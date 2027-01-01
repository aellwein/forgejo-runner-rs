// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the first process does.
//!
//! It waits for any child of its process, so these cases run one after another in a single test,
//! in a test binary of their own.

use std::process::Command;

use forgejo_runner::init::supervise;

/// The exit code of a shell that runs `script` under supervision.
async fn exit_code(script: &str) -> u8 {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    supervise(command).await.unwrap()
}

#[tokio::test]
async fn waits_for_children_and_passes_signals_on() {
    assert_eq!(exit_code("exit 3").await, 3);
    assert_eq!(exit_code("kill -KILL $$").await, 137);
    // The parent of the shell is this process, which passes the signal back to the shell.
    for signal in ["TERM", "INT", "HUP", "QUIT"] {
        let script =
            format!("trap 'exit 7' {signal}; kill -{signal} $PPID; while :; do sleep 0.1; done");
        assert_eq!(exit_code(&script).await, 7, "SIG{signal}");
    }
    #[cfg(target_os = "linux")]
    adopts_orphans().await;
}

/// A process whose parent ends is waited for, and does not stay as a zombie.
#[cfg(target_os = "linux")]
async fn adopts_orphans() {
    use rustix::process::{getpid, set_child_subreaper};

    // Orphans come to this process, as they would to the first one.
    set_child_subreaper(Some(getpid())).unwrap();
    let script = r#"
        orphan=$(sleep 0.2 > /dev/null & echo $!)
        sleep 1
        test ! -e "/proc/$orphan"
    "#;
    assert_eq!(exit_code(script).await, 0);
}
