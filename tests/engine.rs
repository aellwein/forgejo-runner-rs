// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests the client against a real engine: set `FORGEJO_RUNNER_TEST_ENGINE` to its socket, or
//! they do nothing.

use std::{
    collections::BTreeMap,
    env,
    future::pending,
    path::{Path, PathBuf},
    process,
    time::Duration,
};

use bytes::Bytes;
use forgejo_runner::engine::{
    Address, Build, Command, Credentials, Engine, EngineError, Exec, Share, Spec,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
    sync::mpsc,
    time,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const IMAGE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

fn engine() -> Option<Engine> {
    let socket = env::var_os("FORGEJO_RUNNER_TEST_ENGINE")?;
    Some(Engine::new(socket.to_str()?.parse::<Address>().unwrap()))
}

/// A container that runs `entrypoint` and shares nothing that matters.
fn spec<'a>(image: &'a str, entrypoint: &'a [String]) -> Spec<'a> {
    static NO_ENV: BTreeMap<String, String> = BTreeMap::new();
    Spec {
        image,
        entrypoint: Some(entrypoint),
        arguments: &[],
        env: &NO_ENV,
        directory: None,
        share: Share::Volume("/shared"),
        network: None,
        ports: &[],
        health: None,
        extras: None,
    }
}

async fn run(engine: &Engine, container: &str, script: &str) -> (Vec<String>, i64) {
    let arguments = ["/bin/sh", "-c", script].map(str::to_owned);
    let env = BTreeMap::from([("GREETING".to_owned(), "hello there".to_owned())]);
    let command = Command {
        arguments: &arguments,
        env: &env,
        directory: Some("/tmp"),
        user: None,
    };
    let Exec { id, mut output } = engine.exec(container, &command).await.unwrap();
    let mut lines = Vec::new();
    while let Some(line) = output.recv().await {
        lines.push(line);
    }
    loop {
        if let Some(code) = engine.exit_code(&id).await.unwrap() {
            return (lines, code);
        }
        time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn runs_commands_and_moves_files() {
    let Some(engine) = engine() else {
        return;
    };
    engine.ping().await.unwrap();
    engine.pull(IMAGE, None, None, None).await.unwrap();
    let image = engine.image(IMAGE).await.unwrap().unwrap();
    assert!(image.env.iter().any(|line| line.starts_with("PATH=")));

    let name = format!("forgejo-runner-test-{}", process::id());
    engine.remove(&name).await.unwrap();
    let wait = ["/bin/sh", "-c", "trap 'exit 0' TERM; sleep 600 & wait $!"].map(str::to_owned);
    let id = engine
        .create(&name, &spec(IMAGE, &wait), None)
        .await
        .unwrap();
    engine.start(&id).await.unwrap();

    let script = "echo \"$GREETING\"; pwd; echo oops >&2; printf last; exit 3";
    let (lines, code) = run(&engine, &id, script).await;
    assert_eq!(code, 3);
    let mut sorted = lines;
    sorted.sort();
    assert_eq!(sorted, ["/tmp", "hello there", "last", "oops"]);

    let file = Path::new("/tmp/a file");
    engine
        .write_file(&id, file, b"from outside", 0o644)
        .await
        .unwrap();
    let (lines, _) = run(
        &engine,
        &id,
        "cat '/tmp/a file'; echo; echo more >> '/tmp/a file'",
    )
    .await;
    assert_eq!(lines, ["from outside"]);
    let content = engine.read_file(&id, file).await.unwrap().unwrap();
    assert_eq!(content, b"from outsidemore\n");
    let missing = engine.read_file(&id, Path::new("/tmp/none")).await.unwrap();
    assert_eq!(missing, None);

    // A restart ends what runs, and keeps the files.
    run(&engine, &id, "sleep 600 > /dev/null 2>&1 & echo $! > pid").await;
    let restarted = time::Instant::now();
    engine.restart(&id).await.unwrap();
    assert!(restarted.elapsed() < Duration::from_secs(4));
    let (_, code) = run(&engine, &id, "kill -0 \"$(cat pid)\"").await;
    assert_ne!(code, 0);

    engine.remove(&id).await.unwrap();
    engine.remove(&id).await.unwrap();
}

#[tokio::test]
async fn tells_what_is_wrong() {
    let Some(engine) = engine() else {
        return;
    };
    assert_eq!(engine.image("forgejo-runner-none:1").await.unwrap(), None);
    assert!(
        engine
            .pull("localhost:1/none:1", None, None, None)
            .await
            .is_err()
    );
    assert!(matches!(
        engine.start("forgejo-runner-none").await,
        Err(EngineError::Refused { .. })
    ));
}

#[tokio::test]
async fn says_when_there_is_no_engine() {
    let engine = Engine::new(Address::Unix("/nonexistent/engine.sock".into()));
    assert!(matches!(
        engine.ping().await,
        Err(EngineError::Connect { .. })
    ));
}

/// An engine that gives every request the same answer, and records what was asked.
struct FakeEngine {
    socket: PathBuf,
    requests: tokio::sync::mpsc::UnboundedReceiver<String>,
}

fn fake_engine(name: &str, status: &'static str, body: &'static str) -> FakeEngine {
    let socket = env::temp_dir().join(format!("engine-{name}-{}", process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let (sender, requests) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0; 4096];
            let read = stream.read(&mut request).await.unwrap();
            sender
                .send(String::from_utf8_lossy(&request[..read]).into_owned())
                .unwrap();
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    FakeEngine { socket, requests }
}

#[tokio::test]
async fn reports_the_error_of_a_pull() {
    let answer = "{\"status\":\"Pulling\"}\n\n{\"error\":\"no such image\"}\n";
    let mut fake = fake_engine("pull", "200 OK", answer);

    let error = Engine::new(Address::Unix(fake.socket.clone()))
        .pull("registry/image:1", Some("linux/arm64"), None, None)
        .await
        .unwrap_err();

    assert!(matches!(error, EngineError::Pull(message) if message == "no such image"));
    let request = fake.requests.recv().await.unwrap();
    assert!(
        request.starts_with(
            "POST /v1.41/images/create?fromImage=registry%2Fimage&tag=1&platform=linux%2Farm64 "
        ),
        "{request}"
    );
}

#[tokio::test]
async fn passes_on_the_progress_of_a_pull() {
    let answer = concat!(
        "{\"status\":\"Pulling from library/a\",\"id\":\"1\"}\n",
        "{\"status\":\"Downloading\",\"progressDetail\":{\"current\":5},\"id\":\"f\"}\n",
        "{\"status\":\"Download complete\",\"progressDetail\":{},\"id\":\"f\"}\n",
        "{\"stream\":\"Copying blob\\n\"}\n",
        "{\"status\":\"Digest: 1\"}\n",
        "{\"id\":\"sha256:1\"}",
    );
    let fake = fake_engine("progress", "200 OK", answer);
    let engine = Engine::new(Address::Unix(fake.socket.clone()));
    let (said, mut progress) = mpsc::channel(16);

    engine
        .pull("image:1", None, None, Some(&said))
        .await
        .unwrap();

    drop(said);
    let mut lines = Vec::new();
    while let Some(line) = progress.recv().await {
        lines.push(line);
    }
    let expected = [
        "1: Pulling from library/a",
        "f: Download complete",
        "Copying blob",
        "Digest: 1",
    ];
    assert_eq!(lines, expected);
}

#[tokio::test]
async fn loses_no_line_of_a_build_that_is_read_slowly() {
    let answer = "{\"stream\":\"line\\n\"}\n".repeat(10_000);
    let fake = fake_engine("build", "200 OK", answer.leak());
    let engine = Engine::new(Address::Unix(fake.socket.clone()));

    let mut building = engine.build(Build {
        tag: "a:1".to_owned(),
        dockerfile: "Dockerfile".to_owned(),
        context: Bytes::new(),
    });
    // Long enough for more lines than wait at a time.
    time::sleep(Duration::from_millis(500)).await;
    let mut lines = 0;
    while building.output.recv().await.is_some() {
        lines += 1;
    }

    assert_eq!(lines, 10_000);
    assert!(building.succeeded.await.unwrap());
}

#[tokio::test]
async fn says_that_the_output_was_cut_off() {
    let socket = env::temp_dir().join(format!("engine-cut-{}", process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let _ = stream.read(&mut request).await.unwrap();
        // Promises more than it sends.
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n";
        stream.write_all(answer.as_bytes()).await.unwrap();
    });

    let mut output = Engine::new(Address::Unix(socket)).logs("a").await.unwrap();

    let line = output.recv().await.unwrap_or_default();
    assert!(
        line.starts_with("The output of the container engine was cut off: "),
        "{line}"
    );
    assert_eq!(output.recv().await, None);
}

#[tokio::test]
async fn passes_on_an_error_that_is_not_json() {
    let fake = fake_engine("refused", "500 Internal Server Error", "it broke\n");
    let engine = Engine::new(Address::Unix(fake.socket.clone()));

    for error in [
        engine.ping().await.unwrap_err(),
        engine
            .create("name", &spec("image", &[]), Some("linux/arm64"))
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error, EngineError::Refused { message, .. } if message == "it broke"));
    }
}

#[tokio::test]
async fn refuses_an_answer_that_is_too_large() {
    let body = Box::leak("a".repeat(2 * 1024 * 1024).into_boxed_str());
    let fake = fake_engine("large", "200 OK", body);

    let error = Engine::new(Address::Unix(fake.socket.clone()))
        .ping()
        .await
        .unwrap_err();

    assert!(matches!(error, EngineError::TooLarge), "{error}");
}

/// The clock is paused, so that waiting for the limits takes no time.
#[tokio::test(start_paused = true)]
async fn gives_up_on_an_engine_that_stays_silent() {
    let socket = env::temp_dir().join(format!("engine-silent-{}", process::id()));
    let _ = std::fs::remove_file(&socket);
    // Connections are accepted by the system, and nobody reads them.
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let engine = Engine::new(Address::Unix(socket.clone()));
    let command = Command {
        arguments: &[],
        env: &BTreeMap::new(),
        directory: None,
        user: None,
    };

    let ping = engine.ping().await.unwrap_err();
    let exec = engine.exec("id", &command).await.map(drop).unwrap_err();
    let write = engine
        .write_file("id", Path::new("/tmp/file"), b"", 0o644)
        .await
        .unwrap_err();

    let logs = engine.logs("id").await.map(drop).unwrap_err();

    for error in [ping, exec, write, logs] {
        assert!(matches!(error, EngineError::Timeout), "{error}");
    }
}

/// The command is made, and then the engine stays silent when asked to start it.
#[tokio::test]
async fn gives_up_when_a_command_does_not_start() {
    let socket = env::temp_dir().join(format!("engine-mute-{}", process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        let mut request = [0; 4096];
        let (mut first, _) = listener.accept().await.unwrap();
        assert!(first.read(&mut request).await.unwrap() > 0);
        let answer = "HTTP/1.1 201 Created\r\ncontent-length: 10\r\n\r\n{\"Id\":\"x\"}";
        first.write_all(answer.as_bytes()).await.unwrap();
        let (mut second, _) = listener.accept().await.unwrap();
        assert!(second.read(&mut request).await.unwrap() > 0);
        // From here the clock jumps ahead, so the limit takes no time.
        time::pause();
        pending::<()>().await;
    });
    let command = Command {
        arguments: &[],
        env: &BTreeMap::new(),
        directory: None,
        user: None,
    };

    let error = Engine::new(Address::Unix(socket.clone()))
        .exec("id", &command)
        .await
        .map(drop);

    assert!(matches!(error, Err(EngineError::Timeout)));
}

#[tokio::test]
async fn follows_a_container_and_ends_it() {
    let Some(engine) = engine() else {
        return;
    };
    engine.pull(IMAGE, None, None, None).await.unwrap();
    let name = format!("forgejo-runner-test-followed-{}", process::id());
    engine.remove(&name).await.unwrap();
    let script = ["/bin/sh", "-c", "echo started; sleep 600"].map(str::to_owned);
    let id = engine
        .create(&name, &spec(IMAGE, &script), None)
        .await
        .unwrap();
    engine.start(&id).await.unwrap();
    let mut output = engine.logs(&id).await.unwrap();
    assert_eq!(output.recv().await.as_deref(), Some("started"));

    engine.kill(&id).await.unwrap();

    assert_ne!(engine.wait(&id).await.unwrap(), 0);
    assert_eq!(output.recv().await, None);
    engine.remove(&id).await.unwrap();
    assert!(engine.kill(&id).await.is_err());
    assert!(engine.wait(&id).await.is_err());
}

#[tokio::test]
async fn speaks_to_an_engine_over_tcp() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1.41/_ping"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let address = server.uri().replace("http://", "tcp://");

    let engine = Engine::new(address.parse().unwrap());

    engine.ping().await.unwrap();
    let gone = Engine::new("tcp://127.0.0.1:1".parse().unwrap());
    assert!(matches!(
        gone.ping().await,
        Err(EngineError::Connect { .. })
    ));
}

#[tokio::test]
async fn sends_the_credentials_of_a_pull_as_a_header() {
    let mut fake = fake_engine("login", "200 OK", "{}\n");
    let credentials = Credentials {
        username: "a-user".to_owned(),
        password: "not-a-real-password".to_owned(),
    };

    Engine::new(Address::Unix(fake.socket.clone()))
        .pull("registry/image:1", None, Some(&credentials), None)
        .await
        .unwrap();

    let request = fake.requests.recv().await.unwrap().to_lowercase();
    assert!(request.contains("\r\nx-registry-auth: ey"), "{request}");
    assert!(!request.contains("not-a-real-password"), "{request}");
}
