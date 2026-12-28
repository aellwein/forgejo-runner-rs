use std::time::Duration;

use forgejo_runner::{
    client::Client,
    config::{self, Config},
    poll::Poller,
    proto::runner::{
        FetchTaskResponse, Result as TaskResult, Task, UpdateLogRequest, UpdateLogResponse,
        UpdateTaskRequest, UpdateTaskResponse,
    },
};
use prost::Message;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

const FETCH: &str = "/api/actions/runner.v1.RunnerService/FetchTask";
const LOG: &str = "/api/actions/runner.v1.RunnerService/UpdateLog";
const UPDATE: &str = "/api/actions/runner.v1.RunnerService/UpdateTask";

fn poller(server: &MockServer) -> Poller {
    let config = Config::load(|name| {
        Some(match name {
            config::URL => server.uri(),
            config::UUID => "c9e50be9-a7c3-4aee-ba35-624c4ff8c519".to_owned(),
            config::TOKEN => "not-a-real-token".to_owned(),
            config::LABELS => "docker".to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    Poller::new(Client::new(&config).unwrap(), Duration::from_millis(1))
}

fn protobuf(message: &impl Message) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_bytes(message.encode_to_vec())
}

async fn offer_one_task(server: &MockServer) {
    let answer = FetchTaskResponse {
        task: Some(Task {
            id: 7,
            ..Task::default()
        }),
        ..FetchTaskResponse::default()
    };
    Mock::given(path(FETCH))
        .respond_with(protobuf(&answer))
        .mount(server)
        .await;
}

async fn received<T: Message + Default>(server: &MockServer, at: &str) -> Vec<T> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == at)
        .map(|request| T::decode(request.body.as_slice()).unwrap())
        .collect()
}

/// Takes one line at a time, to show that the rest is sent again.
fn take_one_line(request: &Request) -> ResponseTemplate {
    let sent = UpdateLogRequest::decode(request.body.as_slice()).unwrap();
    protobuf(&UpdateLogResponse {
        ack_index: sent.index + i64::from(!sent.rows.is_empty()),
    })
}

#[tokio::test]
async fn sends_the_whole_log_and_then_the_result() {
    let server = MockServer::start().await;
    offer_one_task(&server).await;
    Mock::given(path(LOG))
        .respond_with(take_one_line)
        .mount(&server)
        .await;
    // The first report of the result fails and is repeated.
    Mock::given(path(UPDATE))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(UPDATE))
        .respond_with(protobuf(&UpdateTaskResponse::default()))
        .mount(&server)
        .await;

    assert!(poller(&server).poll_once().await.unwrap());

    let logs: Vec<UpdateLogRequest> = received(&server, LOG).await;
    assert_eq!(
        logs.iter().map(|log| log.index).collect::<Vec<_>>(),
        [0, 1],
        "the retry of the result must not send to the closed log"
    );
    assert!(logs.iter().all(|log| log.task_id == 7 && log.no_more));
    let updates: Vec<UpdateTaskRequest> = received(&server, UPDATE).await;
    assert_eq!(updates.len(), 2);
    let state = updates[1].state.as_ref().unwrap();
    assert_eq!(state.result(), TaskResult::Failure);
    assert!(state.stopped_at.is_some());
}

#[tokio::test]
async fn repeats_the_request_key_until_a_fetch_succeeds() {
    let server = MockServer::start().await;
    Mock::given(path(FETCH))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path(FETCH))
        .respond_with(protobuf(&FetchTaskResponse::default()))
        .mount(&server)
        .await;

    let mut poller = poller(&server);
    assert!(poller.poll_once().await.is_err());
    assert!(!poller.poll_once().await.unwrap());
    assert!(!poller.poll_once().await.unwrap());

    let keys: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| request.headers["x-runner-request-key"].clone())
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
}
