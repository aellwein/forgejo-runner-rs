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
        self.call("ping.v1.PingService/Ping", &request).await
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
        self.call("runner.v1.RunnerService/Declare", request).await
    }

    async fn call<Response: Message + Default>(
        &self,
        method: &str,
        request: &impl Message,
    ) -> Result<Response, ClientError> {
        let response = self
            .http
            .post(format!("{}/{method}", self.base))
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
