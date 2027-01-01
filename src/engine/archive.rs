// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Files travel to and from containers as tar archives.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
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

/// The archive of a directory as the engine gives it, with the paths below that directory.
pub(super) fn below(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut builder = Builder::new(Vec::new());
    for entry in Archive::new(archive).entries()? {
        let entry = entry?;
        let path: PathBuf = entry.path()?.components().skip(1).collect();
        if path.as_os_str().is_empty() {
            continue;
        }
        let mut header = entry.header().clone();
        match entry.link_name()? {
            // A hard link names another entry, a symbolic link any path.
            Some(target) if header.entry_type() == EntryType::Link => {
                let target: PathBuf = target.components().skip(1).collect();
                builder.append_link(&mut header, path, target)?;
            }
            Some(target) => builder.append_link(&mut header, path, target)?,
            None => builder.append_data(&mut header, path, entry)?,
        }
    }
    builder.into_inner()
}

/// The content of the single file of an archive.
pub(super) fn unpack(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = Archive::new(archive);
    let entry = archive
        .entries()?
        .next()
        .ok_or_else(|| io::Error::other("an empty archive"))??;
    let largest = u64::try_from(LARGEST_FILE).unwrap_or(u64::MAX);
    let header = entry.header();
    if header.entry_type() != EntryType::Regular || entry.size() > largest {
        return Err(io::Error::other("not a file of at most 1 MiB"));
    }
    let mut content = Vec::new();
    entry.take(largest).read_to_end(&mut content)?;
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
    fn takes_the_name_of_the_directory_off_the_paths() {
        let mut builder = Builder::new(Vec::new());
        builder.append_dir("action", ".").unwrap();
        let mut header = Header::new_gnu();
        header.set_size(1);
        builder
            .append_data(&mut header, "action/file", &b"x"[..])
            .unwrap();
        for (name, kind, target) in [
            ("action/soft", EntryType::Symlink, "file"),
            ("action/hard", EntryType::Link, "action/file"),
        ] {
            let mut header = Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(0);
            builder.append_link(&mut header, name, target).unwrap();
        }

        let below = below(&builder.into_inner().unwrap()).unwrap();

        let entries: Vec<_> = Archive::new(below.as_slice())
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let target = entry.link_name().unwrap().map(|t| t.into_owned());
                (entry.path().unwrap().into_owned(), target)
            })
            .collect();
        let file = Some(PathBuf::from("file"));
        assert_eq!(
            entries,
            [
                ("file".into(), None),
                ("soft".into(), file.clone()),
                ("hard".into(), file),
            ]
        );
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
