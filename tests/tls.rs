// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! TLS to the engine, with certificates that are made for each run with `openssl`, and are gone
//! with it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::Arc,
};

use forgejo_runner::{
    config::{self, Config, ConfigError},
    engine::{Engine, EngineError},
};
use rustls::{
    RootCertStore, ServerConfig, SupportedProtocolVersion,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
    version::{TLS12, TLS13},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

/// A directory of certificates, which goes with the value.
struct Certificates(PathBuf);

impl Drop for Certificates {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn openssl(directory: &Path, arguments: &str) {
    let output = Command::new("openssl")
        .args(arguments.split_whitespace())
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(output.status.success(), "openssl {arguments}");
}

impl Certificates {
    /// An authority with a certificate for an engine on this machine, `server.pem`, and one for
    /// the runner, `cert.pem`.
    fn create(name: &str) -> Self {
        let directory = env::temp_dir().join(format!("runner-tls-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        openssl(
            &directory,
            "req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=authority \
             -keyout ca-key.pem -out ca.pem",
        );
        for (certificate, key, usage) in [
            ("server.pem", "server-key.pem", "serverAuth"),
            ("cert.pem", "key.pem", "clientAuth"),
        ] {
            let extensions = format!(
                "basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage={usage}\n"
            );
            fs::write(directory.join("extensions"), extensions).unwrap();
            openssl(
                &directory,
                &format!(
                    "req -newkey rsa:2048 -nodes -subj /CN={usage} -keyout {key} -out request"
                ),
            );
            openssl(
                &directory,
                &format!(
                    "x509 -req -in request -CA ca.pem -CAkey ca-key.pem -CAcreateserial -days 1 \
                     -extfile extensions -out {certificate}"
                ),
            );
        }
        Self(directory)
    }

    fn certificate(&self, file: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_file(self.0.join(file)).unwrap()
    }

    /// Serves one answer to a client that the authority knows, and returns its address.
    async fn engine(&self) -> String {
        self.engine_speaking(&TLS13).await
    }

    /// Like [`engine`](Self::engine), with this version of TLS alone.
    async fn engine_speaking(&self, version: &'static SupportedProtocolVersion) -> String {
        let mut authorities = RootCertStore::empty();
        authorities.add(self.certificate("ca.pem")).unwrap();
        let provider = Arc::new(rustls_graviola::default_provider());
        let clients = WebPkiClientVerifier::builder_with_provider(
            Arc::new(authorities),
            Arc::clone(&provider),
        )
        .build()
        .unwrap();
        let key = PrivateKeyDer::from_pem_file(self.0.join("server-key.pem")).unwrap();
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[version])
            .unwrap()
            .with_client_cert_verifier(clients)
            .with_single_cert(vec![self.certificate("server.pem")], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("tcp://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let Ok(mut stream) = acceptor.accept(stream).await else {
                return;
            };
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nOK";
            stream.write_all(answer.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        });
        address
    }
}

fn load(address: &str, certificates: Option<&Path>) -> Result<Engine, ConfigError> {
    let directory = certificates.map(|directory| directory.display().to_string());
    Config::load(|name| match name {
        config::URL => Some("https://forge.example.org".to_owned()),
        config::UUID => Some("c9e50be9-a7c3-4aee-ba35-624c4ff8c519".to_owned()),
        config::TOKEN => Some("not-a-real-token".to_owned()),
        config::LABELS => Some("test:host".to_owned()),
        config::ENGINE => Some(address.to_owned()),
        config::DOCKER_CERT_PATH => directory.clone(),
        _ => None,
    })
    .map(|config| config.engine)
}

#[tokio::test]
async fn speaks_to_an_engine_that_knows_the_runner() {
    let certificates = Certificates::create("good");
    let address = certificates.engine().await;

    let engine = load(&address, Some(&certificates.0)).unwrap();

    assert!(!engine.is_exposed());
    assert!(!format!("{engine:?}").contains("PRIVATE"));
    engine.ping().await.unwrap();
}

#[tokio::test]
async fn refuses_an_engine_of_another_authority_and_is_refused_by_it() {
    let certificates = Certificates::create("own");
    let others = Certificates::create("other");

    // The engine shows a certificate that the runner does not trust.
    let address = others.engine().await;
    let engine = load(&address, Some(&certificates.0)).unwrap();
    assert!(matches!(
        engine.ping().await,
        Err(EngineError::Connect { .. })
    ));

    // The runner shows one that the engine does not trust.
    let address = others.engine().await;
    fs::copy(others.0.join("ca.pem"), certificates.0.join("ca.pem")).unwrap();
    let engine = load(&address, Some(&certificates.0)).unwrap();
    assert!(engine.ping().await.is_err());
}

#[tokio::test]
async fn refuses_an_engine_without_tls_1_3() {
    let certificates = Certificates::create("old");
    let address = certificates.engine_speaking(&TLS12).await;

    let engine = load(&address, Some(&certificates.0)).unwrap();

    assert!(matches!(
        engine.ping().await,
        Err(EngineError::Connect { .. })
    ));
}

#[test]
fn does_without_tls_only_where_no_one_else_can_reach() {
    for address in ["tcp://127.0.0.1:1", "tcp://localhost:1"] {
        assert!(load(address, None).unwrap().is_exposed(), "{address}");
    }
    let socket = load("unix:///engine.sock", Some(Path::new("/nonexistent"))).unwrap();
    assert!(!socket.is_exposed());
    assert!(matches!(
        load("tcp://engine.example:2376", None),
        Err(ConfigError::Exposed(_))
    ));
}

#[test]
fn says_which_certificates_cannot_be_used() {
    let certificates = Certificates::create("broken");
    let why = |directory: &Path| {
        let Err(ConfigError::Certificates(error)) =
            load("tcp://engine.example:2376", Some(directory))
        else {
            return String::new();
        };
        error.to_string()
    };
    let directory = &certificates.0;
    fs::copy(directory.join("server-key.pem"), directory.join("key.pem")).unwrap();
    assert_eq!(why(directory), "the certificates cannot be used");
    fs::write(directory.join("key.pem"), "").unwrap();
    assert!(why(directory).ends_with("key.pem"));
    fs::write(directory.join("cert.pem"), "no certificate").unwrap();
    assert!(why(directory).ends_with("cert.pem"));
    fs::write(directory.join("ca.pem"), "-----BEGIN CERTIFICATE-----\n").unwrap();
    assert!(why(directory).ends_with("ca.pem"));
}
