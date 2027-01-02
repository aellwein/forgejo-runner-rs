// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Fetches one commit of a repository over HTTP.

use std::{
    error::Error,
    num::NonZeroU32,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use gix::{
    Commit, Repository,
    bstr::BString,
    credentials::{helper::Action, protocol::Outcome},
    progress::Discard,
    remote::{Direction, fetch::Shallow, fetch::Tags},
    sec::identity::Credentials as Identity,
};

use super::{ActionError, read_error};

/// What a server wants to see of who fetches. It must not be logged.
#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// Where the fetched commit is referred to, the best match first.
const TAG: &str = "refs/action/tag";
const BRANCH: &str = "refs/action/branch";
const COMMIT: &str = "refs/action/commit";

fn fetch_error(error: impl Error + Send + Sync + 'static) -> ActionError {
    ActionError::Fetch(Box::new(error))
}

fn refspecs(git_ref: &str) -> Vec<BString> {
    let is_commit = git_ref.len() == 40 && git_ref.bytes().all(|b| b.is_ascii_hexdigit());
    if is_commit {
        vec![format!("+{git_ref}:{COMMIT}").into()]
    } else {
        vec![
            format!("+refs/tags/{git_ref}:{TAG}").into(),
            format!("+refs/heads/{git_ref}:{BRANCH}").into(),
        ]
    }
}

/// Fetches `git_ref` of the repository at `url` into a new repository at `directory`. The result
/// is found by [`commit`].
pub(super) fn fetch(
    url: &str,
    git_ref: &str,
    credentials: Option<Credentials>,
    directory: &Path,
    interrupt: &AtomicBool,
) -> Result<Repository, ActionError> {
    // Isolated, so that no configuration and no credential helper of the machine plays a part.
    let repository = gix::ThreadSafeRepository::init_opts(
        directory,
        gix::create::Kind::Bare,
        gix::create::Options::default(),
        gix::open::Options::isolated(),
    )
    .map_err(fetch_error)?
    .to_thread_local();
    {
        let mut remote = repository.remote_at(url).map_err(fetch_error)?;
        remote
            .replace_refspecs(refspecs(git_ref), Direction::Fetch)
            .map_err(fetch_error)?;
        let remote = remote.with_fetch_tags(Tags::None);
        let mut connection = remote.connect(Direction::Fetch).map_err(fetch_error)?;
        connection.set_credentials(move |action| {
            Ok(match (action, &credentials) {
                (Action::Get(context), Some(credentials)) => Some(Outcome {
                    credentials: Identity::UsernamePassword {
                        username: credentials.username.clone(),
                        password: credentials.password.clone(),
                        oauth_refresh_token: None,
                    },
                    next: context.into(),
                }),
                // Nothing is asked for, and nothing is stored.
                _ => None,
            })
        });
        let prepared = connection
            .prepare_fetch(Discard, Default::default())
            .map_err(fetch_error)?;
        // `gix` would fail too, but only with the refspecs in its message.
        if prepared.ref_map().mappings.is_empty() {
            return Err(ActionError::UnknownRef(git_ref.to_owned()));
        }
        prepared
            .with_shallow(Shallow::DepthAtRemote(NonZeroU32::MIN))
            .receive(Discard, &|| interrupt.load(Ordering::Relaxed))
            .map_err(fetch_error)?;
    }
    Ok(repository)
}

/// The fetched commit. Like git, a tag wins over a branch of the same name.
pub(super) fn commit<'a>(
    repository: &'a Repository,
    git_ref: &str,
) -> Result<Commit<'a>, ActionError> {
    for name in [TAG, BRANCH, COMMIT] {
        let found = repository.try_find_reference(name).map_err(read_error)?;
        if let Some(mut reference) = found {
            // An annotated tag points to its commit.
            return reference.peel_to_commit().map_err(read_error);
        }
    }
    Err(ActionError::UnknownRef(git_ref.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process};

    use super::*;

    #[test]
    fn finds_no_commit_where_nothing_was_fetched() {
        let directory = env::temp_dir().join(format!("runner-git-{}", process::id()));
        let repository = gix::init_bare(&directory).unwrap();

        let found = commit(&repository, "v1");

        assert!(matches!(found, Err(ActionError::UnknownRef(name)) if name == "v1"));
        fs::remove_dir_all(directory).unwrap();
    }
}
