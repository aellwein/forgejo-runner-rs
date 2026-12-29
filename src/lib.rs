// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A Forgejo Actions runner.

pub mod action;
pub mod cache;
pub mod client;
pub mod commands;
pub mod config;
pub mod context;
pub mod engine;
pub mod expression;
pub mod init;
pub mod job;
pub mod label;
mod lines;
pub mod mask;
pub mod poll;
pub mod process;
pub mod proto;
pub mod report;
pub mod workflow;
