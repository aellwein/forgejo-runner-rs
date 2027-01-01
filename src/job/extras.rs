// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the `volumes`, `options` and `credentials` of a container come to.

use crate::{
    engine::{Credentials, Extras, Health},
    expression::Scope,
    volumes::AllowedVolumes,
    workflow::Access,
};

use super::options;

/// It holds secrets, so it has no `Debug`.
#[derive(Default)]
pub(super) struct Granted {
    pub(super) extras: Extras,
    pub(super) health: Option<Health>,
    pub(super) credentials: Option<Credentials>,
    /// What the log of the job says about what is ignored.
    pub(super) notes: Vec<String>,
}

/// Evaluates what `access` asks for, and leaves out the volumes that are not allowed.
pub(super) fn grant(
    access: &Access,
    scope: &Scope<'_>,
    allowed: &AllowedVolumes,
) -> Result<Granted, String> {
    let text = |text: &str| scope.interpolate(text).map_err(|error| error.to_string());
    let credentials = match &access.credentials {
        None => None,
        Some(written) => {
            let field = |name: &str| {
                let written = written.get(name).filter(|_| written.len() == 2);
                let written = written.ok_or("`credentials` take a `username` and a `password`")?;
                // The error could quote what is secret.
                match scope.interpolate(written) {
                    Ok(value) if !value.is_empty() => Ok(value),
                    Ok(_) => Err(format!("the {name} of the `credentials` is empty")),
                    Err(_) => Err(format!("cannot evaluate the {name} of the `credentials`")),
                }
            };
            Some(Credentials {
                username: field("username")?,
                password: field("password")?,
            })
        }
    };
    let mut volumes = Vec::new();
    for volume in &access.volumes {
        volumes.push(text(volume)?);
    }
    let options::Options {
        health,
        mut extras,
        ignored,
    } = options::read(&text(&access.options)?).map_err(|error| error.to_string())?;
    volumes.append(&mut extras.volumes);
    let mut notes: Vec<String> = ignored
        .iter()
        .map(|name| format!("The option {name} is not supported, and is ignored."))
        .collect();
    let (volumes, refused): (Vec<_>, Vec<_>) = volumes
        .into_iter()
        .partition(|volume| allowed.allows(volume));
    notes.extend(
        refused
            .iter()
            .map(|volume| format!("The volume {volume:?} is not allowed, and is ignored.")),
    );
    extras.volumes = volumes;
    Ok(Granted {
        extras,
        health,
        credentials,
        notes,
    })
}
