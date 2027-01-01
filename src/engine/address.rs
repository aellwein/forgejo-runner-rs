// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the engine listens.

use std::{
    fmt::{Display, Formatter, Result as FmtResult},
    net::IpAddr,
    path::PathBuf,
    str::FromStr,
};

use thiserror::Error;
use url::Url;

/// The port of the API without TLS.
const PORT: u16 = 2375;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// A Unix socket.
    Unix(PathBuf),
    /// `host:port`, spoken to without TLS.
    Tcp(String),
}

#[derive(Debug, Error)]
#[error("not the address of an engine, as `unix:///path` or `tcp://host:port`")]
pub struct AddressError;

impl FromStr for Address {
    type Err = AddressError;

    /// Reads `unix:///path`, a path, or `tcp://host[:port]`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.starts_with("tcp://") {
            let url = Url::parse(text).map_err(|_| AddressError)?;
            let bare = matches!(url.path(), "" | "/") && url.username().is_empty();
            let host = url.host_str().filter(|host| bare && !host.is_empty());
            let port = url.port().unwrap_or(PORT);
            return host
                .map(|host| Self::Tcp(format!("{host}:{port}")))
                .ok_or(AddressError);
        }
        let path = PathBuf::from(text.strip_prefix("unix://").unwrap_or(text));
        path.is_absolute()
            .then_some(Self::Unix(path))
            .ok_or(AddressError)
    }
}

impl Address {
    /// Whether it is reached over TCP on a network, where others can get at it too.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        let Self::Tcp(host) = self else {
            return false;
        };
        let name = host
            .rsplit_once(':')
            .map_or(host.as_str(), |(name, _)| name);
        let name = name.trim_start_matches('[').trim_end_matches(']');
        !(name == "localhost"
            || name
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback()))
    }
}

impl Display for Address {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::Unix(path) => write!(f, "unix://{}", path.display()),
            Self::Tcp(host) => write!(f, "tcp://{host}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_others_can_reach() {
        let remote = |text: &str| text.parse::<Address>().unwrap().is_remote();
        for text in [
            "/engine.sock",
            "tcp://localhost:1",
            "tcp://127.1.2.3",
            "tcp://[::1]:1",
        ] {
            assert!(!remote(text), "{text}");
        }
        for text in [
            "tcp://engine:1",
            "tcp://10.0.0.1",
            "tcp://0.0.0.0",
            "tcp://[fd00::1]",
        ] {
            assert!(remote(text), "{text}");
        }
    }

    #[test]
    fn reads_sockets_and_hosts() {
        for (text, address) in [
            ("/run/engine.sock", "unix:///run/engine.sock"),
            ("unix:///run/engine.sock", "unix:///run/engine.sock"),
            ("tcp://127.0.0.1:2000", "tcp://127.0.0.1:2000"),
            ("tcp://engine.example", "tcp://engine.example:2375"),
            ("tcp://[::1]:2000/", "tcp://[::1]:2000"),
        ] {
            let read: Address = text.parse().unwrap();
            assert_eq!(read.to_string(), address, "{text}");
        }
        for text in [
            "engine.sock",
            "unix://engine.sock",
            "tcp://",
            "tcp://user@engine.example",
            "tcp://engine.example/path",
            "tcp://engine.example:port",
            "http://engine.example",
        ] {
            assert!(text.parse::<Address>().is_err(), "{text}");
        }
    }
}
