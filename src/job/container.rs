// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a job runs: where its label says, unless the job names a container of its own.

use std::collections::BTreeMap;

use crate::{
    expression::{ExpressionError, Scope},
    label::Backend,
    workflow::{Env, JobContainer},
};

/// Where the job runs, and the environment of its container, which may hold secrets.
pub(super) fn choose(
    container: Option<&JobContainer>,
    label: Backend,
    scope: &Scope<'_>,
) -> Result<(Backend, Env), ExpressionError> {
    let Some(container) = container else {
        return Ok((label, Env::new()));
    };
    let image = scope.interpolate(&container.image)?;
    if image.is_empty() {
        return Ok((label, Env::new()));
    }
    let mut env = BTreeMap::new();
    for (name, value) in &container.env {
        env.insert(name.clone(), scope.interpolate(value)?);
    }
    let platform = match label {
        Backend::Container { platform, .. } => platform,
        Backend::Host => None,
    };
    Ok((Backend::Container { image, platform }, env))
}
