// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a job runs: where its label says, unless the job names a container of its own.

use crate::{
    expression::Scope,
    label::Backend,
    volumes::AllowedVolumes,
    workflow::{Env, JobContainer},
};

use super::extras::{self, Granted};

/// Where the job runs, and what its container gets. It holds secrets, so it has no `Debug`.
pub(super) struct Chosen {
    pub(super) backend: Backend,
    pub(super) env: Env,
    pub(super) granted: Granted,
}

pub(super) fn choose(
    container: Option<&JobContainer>,
    label: Backend,
    scope: &Scope<'_>,
    allowed: &AllowedVolumes,
) -> Result<Chosen, String> {
    let mut chosen = Chosen {
        backend: label,
        env: Env::new(),
        granted: Granted::default(),
    };
    let Some(container) = container else {
        return Ok(chosen);
    };
    let image = scope
        .interpolate(&container.image)
        .map_err(|error| error.to_string())?;
    // Without an image of its own, the job runs where its label says.
    if !image.is_empty() {
        chosen.env = scope
            .interpolate_values(&container.env)
            .map_err(|error| error.to_string())?;
        let platform = match chosen.backend {
            Backend::Container { platform, .. } => platform,
            Backend::Host => None,
        };
        chosen.backend = Backend::Container { image, platform };
    }
    if matches!(chosen.backend, Backend::Container { .. }) {
        chosen.granted = extras::grant(&container.access, scope, allowed)?;
    }
    Ok(chosen)
}
