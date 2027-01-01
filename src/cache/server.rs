// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTP API of the cache, as `actions/cache` speaks it.

use std::{
    convert::Infallible,
    io::{self, SeekFrom},
    path::Path,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, channel::Channel, combinators::BoxBody};
use hyper::{
    Method, Request, Response, StatusCode, body::Incoming, header, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    net::TcpListener,
    time,
};
use tracing::{debug, warn};
use url::Url;

use crate::cache::{Scope, Shared, store::Refusal};

/// The most bytes of a request that describes an entry.
const LONGEST_REQUEST: usize = 64 * 1024;
const CHUNK: usize = 64 * 1024;

type Answer = Response<BoxBody<Bytes, io::Error>>;

#[derive(Deserialize)]
struct Reservation {
    key: String,
    version: String,
}

#[derive(Deserialize)]
struct Commit {
    size: u64,
}

/// A request that is not answered with what it asks for.
struct Failure(StatusCode, String);

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        let status = match refusal {
            Refusal::Unknown => StatusCode::NOT_FOUND,
            Refusal::Incomplete => StatusCode::BAD_REQUEST,
            Refusal::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Refusal::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, refusal.to_string())
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Refusal::Io(error).into()
    }
}

fn bad(reason: impl ToString) -> Failure {
    Failure(StatusCode::BAD_REQUEST, reason.to_string())
}

/// Answers requests on `listener` until the runtime ends.
pub(super) async fn serve(listener: TcpListener, shared: Arc<Shared>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                warn!(%error, "cannot accept a connection to the cache");
                // Such as too many open files, which needs time to pass.
                time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let service = service_fn(move |request| answer(Arc::clone(&shared), request));
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), service);
            if let Err(error) = connection.await {
                debug!(%error, "a connection to the cache failed");
            }
        });
    }
}

async fn answer(shared: Arc<Shared>, request: Request<Incoming>) -> Result<Answer, Infallible> {
    let answer = route(&shared, request).await;
    Ok(answer.unwrap_or_else(|Failure(status, reason)| {
        debug!(%status, reason, "refused a request to the cache");
        reply(status, &json!({ "error": reason }))
    }))
}

async fn route(shared: &Shared, request: Request<Incoming>) -> Result<Answer, Failure> {
    let unknown = || Failure::from(Refusal::Unknown);
    let path = request.uri().path().to_owned();
    let (token, path) = path
        .strip_prefix('/')
        .and_then(|path| path.split_once("/_apis/artifactcache/"))
        .ok_or_else(unknown)?;
    let scope = shared.jobs().get(token).cloned().ok_or_else(unknown)?;
    let (resource, id) = match path.split_once('/') {
        Some((resource, id)) => (resource, Some(id.parse().map_err(bad)?)),
        None => (path, None),
    };
    match (request.method(), resource, id) {
        (&Method::GET, "cache", None) => find(shared, &scope, token, &request),
        (&Method::POST, "caches", None) => {
            let asked: Reservation = read_json(request).await?;
            let key = asked.key.to_lowercase();
            let id = shared.store.reserve(&scope, key, asked.version)?;
            Ok(reply(StatusCode::OK, &json!({ "cacheId": id })))
        }
        (&Method::PATCH, "caches", Some(id)) => upload(shared, &scope, id, request).await,
        (&Method::POST, "caches", Some(id)) => {
            let asked: Commit = read_json(request).await?;
            shared.store.commit(&scope, id, asked.size)?;
            Ok(reply(StatusCode::OK, &json!({})))
        }
        (&Method::GET, "artifacts", Some(id)) => {
            let path = shared.store.read(&scope, id)?;
            Ok(send(&path).await?)
        }
        _ => Err(unknown()),
    }
}

fn find(
    shared: &Shared,
    scope: &Scope,
    token: &str,
    request: &Request<Incoming>,
) -> Result<Answer, Failure> {
    // Only the query of the URL matters.
    let url = Url::parse(&format!("http://cache{}", request.uri())).map_err(bad)?;
    let query = |name: &str| {
        url.query_pairs()
            .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
            .unwrap_or_default()
    };
    // Keys are told apart without regard to case.
    let keys: Vec<String> = query("keys")
        .split(',')
        .filter(|key| !key.is_empty())
        .map(str::to_lowercase)
        .collect();
    let Some((id, key)) = shared.store.find(scope, &keys, &query("version")) else {
        return Ok(empty(StatusCode::NO_CONTENT));
    };
    // The job is told to come back the way it came.
    let host = request.headers().get(header::HOST);
    let host = host
        .and_then(|host| host.to_str().ok())
        .ok_or_else(|| bad("no host"))?;
    let location = format!("http://{host}/{token}/_apis/artifactcache/artifacts/{id}");
    let found = json!({ "result": "hit", "cacheKey": key, "archiveLocation": location });
    Ok(reply(StatusCode::OK, &found))
}

async fn read_json<T: DeserializeOwned>(request: Request<Incoming>) -> Result<T, Failure> {
    let body = Limited::new(request.into_body(), LONGEST_REQUEST);
    let body = body.collect().await.map_err(bad)?.to_bytes();
    serde_json::from_slice(&body).map_err(bad)
}

/// The first byte of the part, from a `Content-Range` such as `bytes 0-1023/*`.
fn start_of_part(request: &Request<Incoming>) -> Option<u64> {
    let range = request.headers().get(header::CONTENT_RANGE)?;
    let range = range.to_str().ok()?.strip_prefix("bytes ")?;
    range.split_once('-')?.0.parse().ok()
}

async fn upload(
    shared: &Shared,
    scope: &Scope,
    id: u64,
    request: Request<Incoming>,
) -> Result<Answer, Failure> {
    let start = start_of_part(&request).ok_or_else(|| bad("no `Content-Range`"))?;
    let (path, limit) = shared.store.upload(scope, id)?;
    let mut file = OpenOptions::new().write(true).open(path).await?;
    file.seek(SeekFrom::Start(start)).await?;
    let mut body = request.into_body();
    let mut end = start;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(bad)?.into_data() else {
            continue;
        };
        end = end.saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
        if end > limit {
            return Err(Refusal::TooLarge.into());
        }
        file.write_all(&data).await?;
    }
    file.flush().await?;
    shared.store.wrote(id, start, end - start)?;
    Ok(reply(StatusCode::OK, &json!({})))
}

/// Answers with the content of the file at `path`.
async fn send(path: &Path) -> io::Result<Answer> {
    let mut file = File::open(path).await?;
    let length = file.metadata().await?.len();
    let (mut sender, body) = Channel::<Bytes, io::Error>::new(1);
    tokio::spawn(async move {
        let mut buffer = vec![0; CHUNK];
        loop {
            match file.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => {
                    let data = Bytes::copy_from_slice(&buffer[..read]);
                    // Fails once the job no longer listens.
                    if sender.send_data(data).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    sender.abort(error);
                    break;
                }
            }
        }
    });
    let mut answer = Response::new(body.boxed());
    answer
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.into());
    Ok(answer)
}

fn full(status: StatusCode, content: Bytes) -> Answer {
    let body = Full::new(content).map_err(|never| match never {});
    let mut answer = Response::new(body.boxed());
    *answer.status_mut() = status;
    answer
}

fn empty(status: StatusCode) -> Answer {
    full(status, Bytes::new())
}

fn reply(status: StatusCode, value: &Value) -> Answer {
    let mut answer = full(status, value.to_string().into());
    let json = header::HeaderValue::from_static("application/json; charset=utf-8");
    answer.headers_mut().insert(header::CONTENT_TYPE, json);
    answer
}
