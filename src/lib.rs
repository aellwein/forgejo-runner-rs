// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A Forgejo Actions runner, an independent rewrite of Forgejo Runner in Rust.
//!
//! This library is the inside of the `forgejo-runner` program, which is what is released. It is
//! public for the program and its tests, and makes no promise to stay as it is: any version may
//! change or remove any of it. Do not build on it.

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
pub mod tls;
pub mod volumes;
pub mod workflow;
