// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The login to the registry of an image.

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use hyper::header::HeaderValue;
use serde_json::json;

use super::EngineError;

/// It holds a password, so it has no `Debug`.
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl Credentials {
    /// As the engine reads them.
    pub(super) fn header(&self) -> Result<HeaderValue, EngineError> {
        let login = json!({ "username": self.username, "password": self.password });
        let encoded = URL_SAFE.encode(login.to_string());
        let mut value =
            HeaderValue::try_from(encoded).map_err(|error| EngineError::Pull(error.to_string()))?;
        value.set_sensitive(true);
        Ok(value)
    }
}
