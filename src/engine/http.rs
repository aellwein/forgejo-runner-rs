// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! One request on a connection of its own, so that an answer can stream for as long as it likes.

use std::path::Path;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Response, body::Incoming, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::UnixStream;

use super::EngineError;

/// The oldest version of the API that has what is used here.
const VERSION: &str = "/v1.41";

/// Sends a request and returns the answer, if it is a success.
pub(super) async fn send(
    socket: &Path,
    method: Method,
    path: &str,
    body: Option<(&str, Bytes)>,
) -> Result<Response<Incoming>, EngineError> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|source| EngineError::Connect {
            path: socket.to_owned(),
            source,
        })?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    // Ends with the answer. Its errors show in the answer too.
    tokio::spawn(connection);

    let mut request = Request::builder()
        .method(method)
        .uri(format!("{VERSION}{path}"))
        .header(header::HOST, "localhost");
    let body = match body {
        Some((content_type, body)) => {
            request = request.header(header::CONTENT_TYPE, content_type);
            body
        }
        None => Bytes::new(),
    };
    let request = request
        .body(Full::new(body))
        .map_err(|error| EngineError::Archive(std::io::Error::other(error)))?;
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
