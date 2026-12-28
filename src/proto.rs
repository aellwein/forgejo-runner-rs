//! Messages of the Forgejo runner protocol, generated from `proto/`.

/// `runner.v1`: declaring the runner, fetching tasks and reporting their state.
pub mod runner {
    include!(concat!(env!("OUT_DIR"), "/runner.v1.rs"));
}

/// `ping.v1`: checking that the server is reachable.
pub mod ping {
    include!(concat!(env!("OUT_DIR"), "/ping.v1.rs"));
}
