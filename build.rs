// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Generates the protocol messages from `proto/`, without needing `protoc`, and notes the commit
//! that is built.

use std::{fs, path::Path, process::Command};

/// Written by Cargo into a published crate, which has no repository.
const PACKAGED: &str = ".cargo_vcs_info.json";
/// Gets a line with every change of `HEAD`.
const HEAD_LOG: &str = ".git/logs/HEAD";

/// The hash of the commit that the sources are of, where it can be told.
fn commit() -> Option<String> {
    if let Ok(info) = fs::read_to_string(PACKAGED) {
        let (_, rest) = info.split_once("\"sha1\"")?;
        return rest.split('"').nth(1).map(str::to_owned);
    }
    // A repository further up would be of something else.
    if !Path::new(".git").exists() {
        return None;
    }
    if Path::new(HEAD_LOG).exists() {
        println!("cargo::rerun-if-changed={HEAD_LOG}");
    }
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let descriptors = protox::compile(
        ["runner/v1/messages.proto", "ping/v1/messages.proto"],
        ["proto"],
    )?;
    prost_build::Config::new().compile_fds(descriptors)?;
    println!("cargo::rerun-if-changed=proto");
    let commit = commit().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=FORGEJO_RUNNER_COMMIT={commit}");
    Ok(())
}
