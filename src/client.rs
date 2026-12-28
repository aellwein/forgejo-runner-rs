// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Client of the runner API: unary calls of the Connect protocol with protobuf bodies.

use std::time::Duration;

use prost::Message;
use reqwest::{
    StatusCode,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    config::Config,
    proto::{ping, runner},
};

const TIMEOUT: Duration = Duration::from_secs(60);
const PROTOBUF: &str = "application/proto";

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("cannot reach the server")]
    Transport(#[from] reqwest::Error),
    #[error("the server answered {status}: {message}")]
    Server { status: StatusCode, message: String },
    #[error("cannot decode the answer of the server")]
    Decode(#[from] prost::DecodeError),
}

impl ClientError {
    /// Whether the same call can succeed later.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Server { status, .. } => {
                status.is_server_error() || *status == StatusCode::TOO_MANY_REQUESTS
            }
            Self::Decode(_) => false,
        }
    }
}

#[derive(Deserialize)]
struct ConnectError {
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    /// Builds a client that authenticates as the runner of `config`.
    ///
    /// # Errors
    ///
    /// Fails if TLS cannot be set up.
    pub fn new(config: &Config) -> Result<Self, ClientError> {
        // Fails only if a provider is installed already, which serves as well.
        let _ = rustls_graviola::default_provider().install_default();

        let mut headers = HeaderMap::new();
        headers.insert(
            "x-runner-uuid",
            HeaderValue::try_from(config.uuid.to_string())
                .expect("a formatted UUID is ASCII, so a valid header value"),
        );
        headers.insert("x-runner-token", config.token.header());
        headers.insert("connect-protocol-version", HeaderValue::from_static("1"));

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(concat!("forgejo-runner-rs/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            // A redirect would forward the token header to wherever it points.
            .redirect(Policy::none())
            .build()?;
        let base = config.url.join("api/actions");

        Ok(Self { http, base })
    }

    /// Checks that the server answers.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the call.
    pub async fn ping(&self, data: &str) -> Result<ping::PingResponse, ClientError> {
        let request = ping::PingRequest { data: data.into() };
        self.call("ping.v1.PingService/Ping", &request, HeaderMap::new())
            .await
    }

    /// Tells the server the version and the labels of this runner.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the runner.
    pub async fn declare(
        &self,
        request: &runner::DeclareRequest,
    ) -> Result<runner::DeclareResponse, ClientError> {
        self.call("runner.v1.RunnerService/Declare", request, HeaderMap::new())
            .await
    }

    /// Asks for a task. The server answers a repeated `request_key` with the same task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the call.
    pub async fn fetch_task(
        &self,
        request: &runner::FetchTaskRequest,
        request_key: Uuid,
    ) -> Result<runner::FetchTaskResponse, ClientError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-runner-request-key",
            HeaderValue::try_from(request_key.to_string())
                .expect("a formatted UUID is ASCII, so a valid header value"),
        );
        self.call("runner.v1.RunnerService/FetchTask", request, headers)
            .await
    }

    /// Reports the state of a task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the report.
    pub async fn update_task(
        &self,
        request: &runner::UpdateTaskRequest,
    ) -> Result<runner::UpdateTaskResponse, ClientError> {
        self.call(
            "runner.v1.RunnerService/UpdateTask",
            request,
            HeaderMap::new(),
        )
        .await
    }

    /// Sends log lines of a task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses the lines.
    pub async fn update_log(
        &self,
        request: &runner::UpdateLogRequest,
    ) -> Result<runner::UpdateLogResponse, ClientError> {
        self.call(
            "runner.v1.RunnerService/UpdateLog",
            request,
            HeaderMap::new(),
        )
        .await
    }

    /// Replaces the summaries of the given steps of a task.
    ///
    /// # Errors
    ///
    /// Fails if the server cannot be reached or refuses them.
    pub async fn update_step_summary(
        &self,
        request: &runner::UpdateStepSummaryRequest,
    ) -> Result<runner::UpdateStepSummaryResponse, ClientError> {
        self.call(
            "runner.v1.RunnerService/UpdateStepSummary",
            request,
            HeaderMap::new(),
        )
        .await
    }

    async fn call<Response: Message + Default>(
        &self,
        method: &str,
        request: &impl Message,
        headers: HeaderMap,
    ) -> Result<Response, ClientError> {
        let response = self
            .http
            .post(format!("{}/{method}", self.base))
            .headers(headers)
            .header(CONTENT_TYPE, PROTOBUF)
            .body(request.encode_to_vec())
            .send()
            .await?;
        let status = response.status();
        let body = response.bytes().await?;
        if status != StatusCode::OK {
            let message = serde_json::from_slice::<ConnectError>(&body)
                .ok()
                .and_then(|error| error.message.or(error.code))
                .unwrap_or_else(|| "no details".to_owned());
            return Err(ClientError::Server { status, message });
        }
        Ok(Response::decode(body)?)
    }
}
