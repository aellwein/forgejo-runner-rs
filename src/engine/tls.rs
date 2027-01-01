// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! TLS to an engine, with certificates on both sides: the runner checks that it speaks to the
//! engine, and shows that it may. Only TLS 1.3 is spoken.

use std::{
    fmt::{Debug, Formatter, Result as FmtResult},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{
        CertificateDer, PrivateKeyDer, ServerName,
        pem::{self, PemObject},
    },
    version::TLS13,
};
use thiserror::Error;
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};

use crate::tls;

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("cannot read {path}")]
    File {
        path: PathBuf,
        #[source]
        source: pem::Error,
    },
    #[error("the certificates cannot be used")]
    Rustls(#[from] rustls::Error),
}

/// Holds the key of the runner, which its `Debug` form does not show.
#[derive(Clone)]
pub struct Tls(Arc<ClientConfig>);

impl Debug for Tls {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str("Tls")
    }
}

/// The certificates in the file `path`, at least one.
fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let read = CertificateDer::pem_file_iter(path)
        .and_then(|certificates| certificates.collect::<Result<Vec<_>, _>>());
    let read = read.and_then(|certificates| {
        let some = !certificates.is_empty();
        some.then_some(certificates).ok_or(pem::Error::NoItemsFound)
    });
    read.map_err(|source| TlsError::File {
        path: path.to_owned(),
        source,
    })
}

impl Tls {
    /// Reads `ca.pem`, `cert.pem` and `key.pem` of `directory`, named as Docker names them.
    ///
    /// # Errors
    ///
    /// Fails if a file cannot be read, or they do not fit together.
    pub fn load(directory: &Path) -> Result<Self, TlsError> {
        let mut roots = RootCertStore::empty();
        for certificate in certificates(&directory.join("ca.pem"))? {
            roots.add(certificate)?;
        }
        let chain = certificates(&directory.join("cert.pem"))?;
        let path = directory.join("key.pem");
        let key = PrivateKeyDer::from_pem_file(&path)
            .map_err(|source| TlsError::File { path, source })?;
        let provider = Arc::new(tls::provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)?;
        Ok(Self(Arc::new(config)))
    }

    /// Speaks TLS over `stream` to the engine at `host:port`.
    pub(super) async fn connect(
        &self,
        host: &str,
        stream: TcpStream,
    ) -> io::Result<TlsStream<TcpStream>> {
        let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
        let name = name.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(name.to_owned()).map_err(io::Error::other)?;
        TlsConnector::from(Arc::clone(&self.0))
            .connect(name, stream)
            .await
    }
}
