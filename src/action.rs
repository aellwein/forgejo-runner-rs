// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Actions that steps use: where they are, and what is in them. Running them is up to the job.

mod git;
mod manifest;
mod pack;
mod reference;
mod uses;

use std::{error::Error as StdError, io, path::Path, sync::atomic::AtomicBool};

use bytes::Bytes;
use thiserror::Error;

pub use self::{
    git::Credentials,
    manifest::{Composite, Container, Input, Manifest, ManifestError, Node, Runs, Source},
    reference::{Reference, same_server},
    uses::{Image, Uses},
};

/// An action as it was fetched.
#[derive(Debug, Clone)]
pub struct Action {
    pub manifest: Manifest,
    /// A tar archive of the whole repository.
    pub files: Bytes,
}

#[derive(Debug, Error)]
pub enum ActionError {
    #[error("cannot fetch it")]
    Fetch(#[source] Box<dyn StdError + Send + Sync>),
    #[error("the repository has no tag, branch or commit {0:?}")]
    UnknownRef(String),
    #[error("cannot read the repository")]
    Repository(#[source] Box<dyn StdError + Send + Sync>),
    #[error("it is larger than {0} MiB")]
    TooLarge(u64),
    #[error("it has no `action.yml`")]
    NoManifest,
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn read_error(error: impl StdError + Send + Sync + 'static) -> ActionError {
    ActionError::Repository(Box::new(error))
}

/// Fetches the action `reference` from `url`, using `scratch`, which must not exist yet and is
/// left for the caller to remove. Blocks, until it is done or `interrupt` is set.
///
/// # Errors
///
/// Fails if the repository cannot be fetched or holds no action that can run.
pub fn fetch(
    reference: &Reference,
    url: &str,
    credentials: Option<Credentials>,
    scratch: &Path,
    interrupt: &AtomicBool,
) -> Result<Action, ActionError> {
    let repository = git::fetch(url, &reference.git_ref, credentials, scratch, interrupt)?;
    let tree = git::commit(&repository, &reference.git_ref)?
        .tree()
        .map_err(read_error)?;
    let manifest = Manifest::parse(&pack::manifest(&tree, &reference.path)?)?;
    let files = pack::archive(&tree)?;
    Ok(Action { manifest, files })
}
