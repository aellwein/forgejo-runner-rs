// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! One request on a connection of its own, so that an answer can stream for as long as it likes.

use std::io;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response,
    body::Incoming,
    client::conn::http1::{self, SendRequest},
    header::{self, HeaderValue},
};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, UnixStream},
};

use super::{Address, EngineError, Tls};

/// The oldest version of the API that has what is used here.
const VERSION: &str = "/v1.41";

async fn handshake(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
) -> Result<SendRequest<Full<Bytes>>, EngineError> {
    let (sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    // Ends with the answer. Its errors show in the answer too.
    tokio::spawn(connection);
    Ok(sender)
}

/// Sends a request and returns the answer, if it is a success.
pub(super) async fn send(
    address: &Address,
    tls: Option<&Tls>,
    method: Method,
    path: &str,
    body: Option<(&str, Bytes)>,
    auth: Option<&HeaderValue>,
) -> Result<Response<Incoming>, EngineError> {
    let unreachable = |source: io::Error| EngineError::Connect {
        address: address.clone(),
        source,
    };
    let (mut sender, host) = match address {
        Address::Unix(path) => {
            let stream = UnixStream::connect(path).await.map_err(unreachable)?;
            (handshake(stream).await?, "localhost")
        }
        Address::Tcp(host) => {
            let stream = TcpStream::connect(host).await.map_err(unreachable)?;
            let sender = match tls {
                Some(tls) => {
                    let stream = tls.connect(host, stream).await.map_err(unreachable)?;
                    handshake(stream).await?
                }
                None => handshake(stream).await?,
            };
            (sender, host.as_str())
        }
    };

    let mut request = Request::builder()
        .method(method)
        .uri(format!("{VERSION}{path}"))
        .header(header::HOST, host);
    if let Some(auth) = auth {
        request = request.header("X-Registry-Auth", auth);
    }
    let body = match body {
        Some((content_type, body)) => {
            request = request.header(header::CONTENT_TYPE, content_type);
            body
        }
        None => Bytes::new(),
    };
    let request = request
        .body(Full::new(body))
        .map_err(|error| EngineError::Archive(io::Error::other(error)))?;
    let answer = sender.send_request(request).await?;

    let status = answer.status();
    if status.is_success() || status == hyper::StatusCode::NOT_MODIFIED {
        return Ok(answer);
    }
    let body = collect(answer, 64 * 1024).await.unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|body| body.get("message")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_owned());
    Err(EngineError::Refused { status, message })
}

/// The whole body of an answer, if it is at most `largest` bytes long.
pub(super) async fn collect(
    answer: Response<Incoming>,
    largest: usize,
) -> Result<Bytes, EngineError> {
    Limited::new(answer.into_body(), largest)
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .map_err(|_| EngineError::TooLarge)
}
