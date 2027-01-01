// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages of the Forgejo runner protocol, generated from `proto/`.

/// `runner.v1`: declaring the runner, fetching tasks and reporting their state.
pub mod runner {
    include!(concat!(env!("OUT_DIR"), "/runner.v1.rs"));
}

/// `ping.v1`: checking that the server is reachable.
pub mod ping {
    include!(concat!(env!("OUT_DIR"), "/ping.v1.rs"));
}
