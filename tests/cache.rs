// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The cache server, spoken to as `actions/cache` does.

use std::{env, fs, path::PathBuf, process};

use forgejo_runner::{
    cache::{Cache, Lease, Options, RunsOn, Scope},
    tls,
};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const API: &str = "_apis/artifactcache";

fn directory(name: &str) -> PathBuf {
    let directory = env::temp_dir().join(format!("runner-served-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&directory);
    directory
}

async fn start(name: &str, size: u64, host: Option<&str>) -> Cache {
    let directory = directory(name);
    let options = Options {
        directory,
        size,
        host: host.map(str::to_owned),
    };
    Cache::start(&options, RunsOn::Host).await.unwrap()
}

fn lease(cache: &Cache) -> Lease {
    let scope = Scope {
        repository: "o/r".to_owned(),
        isolation: None,
    };
    cache.lease(scope, RunsOn::Host).unwrap()
}

fn client() -> Client {
    // Fails only if another test installed it already.
    let _ = tls::provider().install_default();
    Client::builder().no_proxy().build().unwrap()
}

async fn send(
    method: Method,
    url: String,
    body: impl Into<reqwest::Body>,
    range: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = client().request(method, url).body(body);
    if let Some(range) = range {
        request = request.header(header::CONTENT_RANGE, range);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or_default())
}

async fn reserve(url: &str, key: &str) -> u64 {
    let body = json!({ "key": key, "version": "v1", "cacheSize": 8 }).to_string();
    let (status, answer) = send(Method::POST, format!("{url}{API}/caches"), body, None).await;
    assert_eq!(status, StatusCode::OK);
    answer["cacheId"].as_u64().unwrap()
}

#[tokio::test]
async fn stores_an_entry_in_parts_and_gives_it_back() {
    let cache = start("parts", 1024, None).await;
    let lease = lease(&cache);
    let url = lease.url();
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with(&format!("/{}/", lease.token())));
    assert!(!format!("{cache:?}").contains(lease.token()));
    let find = format!("{url}{API}/cache?keys=Deps-ABC%2Cdeps-&version=v1");

    let (status, _) = send(Method::GET, find.clone(), "", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let id = reserve(url, "DEPS-abc").await;
    let entry = format!("{url}{API}/caches/{id}");
    for (range, part) in [("bytes 4-7/*", "5678"), ("bytes 0-3/*", "1234")] {
        let (status, _) = send(Method::PATCH, entry.clone(), part, Some(range)).await;
        assert_eq!(status, StatusCode::OK);
    }
    let commit = json!({ "size": 8 }).to_string();
    let (status, _) = send(Method::POST, entry, commit, None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, found) = send(Method::GET, find, "", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["cacheKey"], "deps-abc");
    let location = found["archiveLocation"].as_str().unwrap();
    let response = client().get(location).send().await.unwrap();
    assert_eq!(response.content_length(), Some(8));
    assert_eq!(response.text().await.unwrap(), "12345678");
}

#[tokio::test]
async fn refuses_what_is_not_right() {
    let cache = start("refuses", 4, None).await;
    let held = lease(&cache);
    let url = held.url().to_owned();
    let id = reserve(&url, "a").await;
    let entry = format!("{url}{API}/caches/{id}");

    for (method, at, body, range, expected) in [
        (Method::PATCH, &entry, "12345", Some("bytes 0-4/*"), 413),
        (Method::PATCH, &entry, "1", None, 400),
        (Method::POST, &entry, r#"{"size":3}"#, None, 400),
        (Method::POST, &entry, "not json", None, 400),
        (Method::POST, &format!("{url}{API}/caches/x"), "", None, 400),
        (
            Method::GET,
            &format!("{url}{API}/artifacts/{id}"),
            "",
            None,
            404,
        ),
        (Method::DELETE, &entry, "", None, 404),
        (Method::GET, &format!("{url}elsewhere"), "", None, 404),
    ] {
        let (status, answer) = send(method.clone(), at.clone(), body, range).await;
        assert_eq!(status.as_u16(), expected, "{method} {at} {answer}");
    }

    // The URL of a job ends with the job.
    drop(held);
    let (status, _) = send(Method::GET, format!("{url}{API}/cache"), "", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tells_jobs_the_address_it_is_given() {
    let cache = start("named", 1024, Some("runner.example.org")).await;
    let scope = Scope {
        repository: "o/r".to_owned(),
        isolation: None,
    };

    let lease = cache.lease(scope, RunsOn::Container).unwrap();

    assert!(lease.url().starts_with("http://runner.example.org:"));
}

/// Sends `request` as it is, and returns what comes back until the server closes.
async fn raw(url: &str, request: &str) -> String {
    let address = url.strip_prefix("http://").unwrap();
    let address = address.split('/').next().unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn takes_requests_of_other_shapes() {
    let cache = start("shapes", 1024, None).await;
    let lease = lease(&cache);
    let (url, token) = (lease.url(), lease.token());
    let id = reserve(url, "a").await;

    // A part in chunks, with something after the last one.
    let upload = format!(
        "PATCH /{token}/{API}/caches/{id} HTTP/1.1\r\nHost: x\r\nContent-Range: bytes 0-7/*\r\n\
         Transfer-Encoding: chunked\r\nTrailer: x-sum\r\nConnection: close\r\n\r\n\
         8\r\n12345678\r\n0\r\nx-sum: 1\r\n\r\n"
    );
    assert!(raw(url, &upload).await.starts_with("HTTP/1.1 200"));
    let commit = json!({ "size": 8 }).to_string();
    send(
        Method::POST,
        format!("{url}{API}/caches/{id}"),
        commit,
        None,
    )
    .await;

    // Without a `Host` there is no way to say where the entry is.
    let find = format!("GET /{token}/{API}/cache?keys=a&version=v1 HTTP/1.0\r\n\r\n");
    assert!(raw(url, &find).await.starts_with("HTTP/1.0 400"));

    assert!(raw(url, "nonsense\r\n\r\n").await.contains("400"));
}

#[tokio::test]
async fn copes_with_files_that_fail_and_jobs_that_leave() {
    let directory = directory("fails");
    let size = 64 * 1024 * 1024;
    let options = Options {
        directory: directory.clone(),
        size,
        host: None,
    };
    let cache = Cache::start(&options, RunsOn::Host).await.unwrap();
    let lease = lease(&cache);
    let url = lease.url();
    let add = async |key: &str, content: Vec<u8>| {
        let id = reserve(url, key).await;
        let entry = format!("{url}{API}/caches/{id}");
        let commit = json!({ "size": content.len() }).to_string();
        send(Method::PATCH, entry.clone(), content, Some("bytes 0-/*")).await;
        send(Method::POST, entry, commit, None).await;
        id
    };

    // A download that is given up half way.
    let large = add("large", vec![7; 16 * 1024 * 1024]).await;
    let location = format!("{url}{API}/artifacts/{large}");
    let mut response = client().get(&location).send().await.unwrap();
    assert!(response.chunk().await.unwrap().is_some());
    drop(response);

    // A directory can be opened, but not read.
    let data = directory.join(large.to_string()).join("data");
    fs::remove_file(&data).unwrap();
    fs::create_dir(&data).unwrap();
    let response = client().get(&location).send().await;
    let content = match response {
        Ok(response) => response.bytes().await,
        Err(error) => Err(error),
    };
    assert!(content.is_err() || content.is_ok_and(|content| content.is_empty()));

    let id = reserve(url, "gone").await;
    fs::remove_dir_all(directory.join(id.to_string())).unwrap();
    let entry = format!("{url}{API}/caches/{id}");
    let (status, _) = send(Method::PATCH, entry, "1", Some("bytes 0-0/*")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    // Replacing an entry whose files are gone already is no reason to fail.
    let old = add("twice", b"1".to_vec()).await;
    fs::remove_dir_all(directory.join(old.to_string())).unwrap();
    let new = add("twice", b"2".to_vec()).await;
    let (status, _) = send(Method::GET, format!("{url}{API}/artifacts/{new}"), "", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn goes_without_a_cache_that_is_off_or_cannot_start() {
    let broken = Options {
        directory: PathBuf::from("/dev/null/cache"),
        size: 1,
        host: None,
    };

    assert!(Cache::optional(None, RunsOn::Host).await.is_none());
    assert!(Cache::optional(Some(&broken), RunsOn::Host).await.is_none());
}
