// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A port of a container that the machine of the engine passes on.

use std::{net::IpAddr, str::FromStr};

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub container: u16,
    pub protocol: Protocol,
    /// The address of the machine that listens, all of them by default.
    pub address: Option<IpAddr>,
    /// The port of the machine, one that is free by default.
    pub host: Option<u16>,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("cannot publish the port {0:?}")]
pub struct PortError(String);

impl Port {
    /// The name of the port of the container, as the engine writes it.
    #[must_use]
    pub fn key(&self) -> String {
        let protocol = match self.protocol {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
        };
        format!("{}/{protocol}", self.container)
    }
}

/// `[[address:]host:]container[/protocol]`, as of `docker create --publish`.
impl FromStr for Port {
    type Err = PortError;

    fn from_str(text: &str) -> Result<Self, PortError> {
        let wrong = || PortError(text.to_owned());
        let number = |text: &str| text.parse::<u16>().ok().filter(|&port| port > 0);
        let (ports, protocol) = match text.split_once('/') {
            None => (text, Protocol::Tcp),
            Some((ports, "tcp")) => (ports, Protocol::Tcp),
            Some((ports, "udp")) => (ports, Protocol::Udp),
            Some(_) => return Err(wrong()),
        };
        let (rest, container) = match ports.rsplit_once(':') {
            Some((rest, container)) => (Some(rest), container),
            None => (None, ports),
        };
        let (address, host) = match rest.map(|rest| rest.rsplit_once(':').ok_or(rest)) {
            None => (None, ""),
            Some(Err(host)) => (None, host),
            Some(Ok((address, host))) => {
                let address = address.trim_start_matches('[').trim_end_matches(']');
                (Some(address.parse().map_err(|_| wrong())?), host)
            }
        };
        let host = match host {
            "" => None,
            host => Some(number(host).ok_or_else(wrong)?),
        };
        Ok(Self {
            container: number(container).ok_or_else(wrong)?,
            protocol,
            address,
            host,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_is_published() {
        let read = |text: &str| {
            let port: Port = text.parse().unwrap();
            let address = port.address.map(|address| address.to_string());
            (port.key(), address, port.host)
        };
        let local = Some("127.0.0.1".to_owned());
        assert_eq!(read("5432"), ("5432/tcp".to_owned(), None, None));
        assert_eq!(read("80:8080/tcp"), ("8080/tcp".to_owned(), None, Some(80)));
        assert_eq!(read("53:53/udp"), ("53/udp".to_owned(), None, Some(53)));
        assert_eq!(
            read("127.0.0.1:1:2"),
            ("2/tcp".to_owned(), local.clone(), Some(1))
        );
        assert_eq!(read("127.0.0.1::2"), ("2/tcp".to_owned(), local, None));
        assert_eq!(read("[::1]:1:2").1.as_deref(), Some("::1"));
    }

    #[test]
    fn refuses_what_is_no_port() {
        for text in ["", "0", "a:1", "1-2", "1/sctp", "host:1:2", "70000:1", "1:"] {
            assert!(text.parse::<Port>().is_err(), "{text}");
        }
    }
}
