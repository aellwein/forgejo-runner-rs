// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Networks in which containers find each other by name.

use hyper::{Method, StatusCode};
use serde_json::json;

use super::{Engine, EngineError};

impl Engine {
    /// # Errors
    ///
    /// Fails if the engine refuses.
    pub async fn create_network(&self, name: &str) -> Result<(), EngineError> {
        let body = json!({ "Name": name, "Labels": { "forgejo-runner-rs": "job" } });
        self.call(Method::POST, "/networks/create", Some(&body))
            .await?;
        Ok(())
    }

    /// Removes a network without containers. One that is not there is fine.
    ///
    /// # Errors
    ///
    /// Fails if the network stays.
    pub async fn remove_network(&self, name: &str) -> Result<(), EngineError> {
        let path = format!("/networks/{name}");
        match self.call(Method::DELETE, &path, None).await {
            Err(EngineError::Refused {
                status: StatusCode::NOT_FOUND,
                ..
            }) => Ok(()),
            answer => answer.map(drop),
        }
    }
}
