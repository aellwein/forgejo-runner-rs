// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Files travel to and from containers as tar archives.

use std::{
    io::{self, Read},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use tar::{Archive, Builder, EntryType, Header};

use super::LARGEST_FILE;

/// An archive with the file at `path`, and the directory to unpack it in.
pub(super) fn pack(path: &Path, content: &[u8], mode: u32) -> io::Result<(String, Vec<u8>)> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("not the path of a file"));
    };
    let mut header = Header::new_gnu();
    header.set_size(content.len().try_into().map_err(io::Error::other)?);
    header.set_mode(mode);
    header.set_mtime(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    );
    let mut builder = Builder::new(Vec::new());
    builder.append_data(&mut header, name, content)?;
    Ok((
        directory.to_string_lossy().into_owned(),
        builder.into_inner()?,
    ))
}

/// The content of the single file of an archive.
pub(super) fn unpack(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = Archive::new(archive);
    let entry = archive
        .entries()?
        .next()
        .ok_or_else(|| io::Error::other("an empty archive"))??;
    let header = entry.header();
    if header.entry_type() != EntryType::Regular || entry.size() > LARGEST_FILE as u64 {
        return Err(io::Error::other("not a file of at most 1 MiB"));
    }
    let mut content = Vec::new();
    entry.take(LARGEST_FILE as u64).read_to_end(&mut content)?;
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_what_it_unpacks() {
        let (directory, archive) = pack(Path::new("/a/b/c"), b"content", 0o644).unwrap();
        assert_eq!(directory, "/a/b");
        assert_eq!(unpack(&archive).unwrap(), b"content");
        assert!(unpack(&[0; 1024]).is_err());
    }

    #[test]
    fn takes_nothing_but_a_small_file() {
        assert!(pack(Path::new("/"), b"", 0o644).is_err());

        let large = vec![0; LARGEST_FILE + 1];
        let (_, archive) = pack(Path::new("/large"), &large, 0o644).unwrap();
        assert!(unpack(&archive).is_err());

        let mut builder = Builder::new(Vec::new());
        builder.append_dir("directory", ".").unwrap();
        assert!(unpack(&builder.into_inner().unwrap()).is_err());
    }
}
