// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Turns the tree of a commit into what is needed to run the action in it: the text of its
//! `action.yml` and a tar archive of its files, which the host and containers can unpack alike.

use std::{path::Path, str};

use bytes::Bytes;
use gix::{Tree, objs::tree::EntryKind, traverse::tree::Recorder};
use tar::{Builder, EntryType, Header};

use super::{ActionError, read_error};

/// The most that the files of an action may hold, as they are kept in memory.
const LARGEST_MIB: u64 = 128;

/// The content of the `action.yml` in the directory `path` of the tree.
pub(super) fn manifest(tree: &Tree<'_>, path: &str) -> Result<String, ActionError> {
    for name in ["action.yml", "action.yaml"] {
        let file = Path::new(path).join(name);
        let entry = tree.lookup_entry_by_path(file).map_err(read_error)?;
        if let Some(entry) = entry.filter(|entry| entry.mode().is_blob()) {
            let blob = entry.object().map_err(read_error)?;
            let text = str::from_utf8(&blob.data).map_err(read_error)?;
            return Ok(text.to_owned());
        }
    }
    Err(ActionError::NoManifest)
}

/// Every file and link of the tree. Submodules are left out.
pub(super) fn archive(tree: &Tree<'_>) -> Result<Bytes, ActionError> {
    let mut entries = Recorder::default();
    tree.traverse()
        .breadthfirst(&mut entries)
        .map_err(read_error)?;
    let mut builder = Builder::new(Vec::new());
    let mut left = LARGEST_MIB * 1024 * 1024;
    for entry in entries.records {
        let kind = entry.mode.kind();
        if matches!(kind, EntryKind::Tree | EntryKind::Commit) {
            continue;
        }
        let path = str::from_utf8(&entry.filepath).map_err(read_error)?;
        let blob = tree.repo().find_blob(entry.oid).map_err(read_error)?;
        let size = u64::try_from(blob.data.len()).unwrap_or(u64::MAX);
        // A link costs its header at least.
        left = left
            .checked_sub(size.max(512))
            .ok_or(ActionError::TooLarge(LARGEST_MIB))?;
        let mut header = Header::new_gnu();
        if kind == EntryKind::Link {
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            let target = str::from_utf8(&blob.data).map_err(read_error)?;
            builder.append_link(&mut header, path, target)?;
        } else {
            header.set_size(size);
            header.set_mode(if kind == EntryKind::BlobExecutable {
                0o755
            } else {
                0o644
            });
            builder.append_data(&mut header, path, blob.data.as_slice())?;
        }
    }
    Ok(builder.into_inner()?.into())
}
