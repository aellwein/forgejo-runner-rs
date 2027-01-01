// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! `hashFiles` of expressions: one SHA-256 over those of the files in the workspace that the
//! patterns name, taken where the job runs. As on GitHub, so that caches keep their keys.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use glob::{MatchOptions, Pattern};
use sha2::{Digest, Sha256};
use tokio::{task, time};

use super::environment::{Container, Environment};

/// How long it may take.
const LIMIT: Duration = Duration::from_secs(60);
/// How many files are hashed by one command in a container.
const BATCH: usize = 500;

type Sum = [u8; 32];

struct Filter {
    pattern: Pattern,
    /// Takes files away that earlier patterns have named.
    negated: bool,
    /// Whether it names a directory, and so only what is in it.
    directory: bool,
    /// The directory that all it names is in: what comes before the first wildcard.
    base: Vec<String>,
}

impl Filter {
    /// `None` for a line that names nothing in `workspace`.
    fn parse(line: &str, workspace: &str) -> Result<Option<Self>, glob::PatternError> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(None);
        }
        let (negated, line) = match line.strip_prefix('!') {
            Some(line) => (true, line.trim_start()),
            None => (false, line),
        };
        let line = if line.starts_with('/') {
            match line
                .strip_prefix(workspace)
                .and_then(|l| l.strip_prefix('/'))
            {
                Some(line) => line,
                None => return Ok(None),
            }
        } else {
            line
        };
        let parts: Vec<&str> = line
            .split('/')
            .filter(|part| !matches!(*part, "" | "."))
            .collect();
        // Stars in a name stand for no more than one does.
        let pattern: Vec<String> = parts
            .iter()
            .map(|&part| {
                let mut part = part.to_owned();
                while part != "**" && part.contains("**") {
                    part = part.replace("**", "*");
                }
                part
            })
            .collect();
        let literal = |part: &&str| !part.contains(['*', '?', '[']);
        Ok(Some(Self {
            pattern: Pattern::new(&pattern.join("/"))?,
            negated,
            directory: line.ends_with('/'),
            base: parts
                .into_iter()
                .take_while(literal)
                .map(str::to_owned)
                .collect(),
        }))
    }

    /// Whether it names `path`, or a directory that it is in.
    fn names(&self, path: &[&str]) -> bool {
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        let longest = path.len() - usize::from(self.directory);
        (1..=longest).any(|end| self.pattern.matches_with(&path[..end].join("/"), options))
    }
}

/// The files that `filters` name, in the order that they are hashed: that of the patterns, and
/// within one the order of names, directory by directory.
fn select(filters: &[Filter], files: Vec<String>) -> Vec<String> {
    let bases: Vec<&[String]> = filters
        .iter()
        .filter(|filter| !filter.negated)
        .map(|filter| filter.base.as_slice())
        .collect();
    // A directory that another one is in stands for both.
    let roots: Vec<&[String]> = bases
        .iter()
        .filter(|base| {
            !bases
                .iter()
                .any(|other| other.len() < base.len() && base.starts_with(other))
        })
        .copied()
        .collect();
    let mut selected: Vec<(usize, Vec<&str>, &String)> = files
        .iter()
        .filter_map(|file| {
            let path: Vec<&str> = file.split('/').collect();
            let named = filters
                .iter()
                .rfind(|filter| filter.names(&path))
                .is_some_and(|filter| !filter.negated);
            let under = |root: &&[String]| {
                root.len() <= path.len() && root.iter().zip(&path).all(|(a, b)| a == b)
            };
            let root = roots.iter().position(under).filter(|_| named)?;
            Some((root, path, file))
        })
        .collect();
    selected.sort();
    selected
        .into_iter()
        .map(|(_, _, file)| file.clone())
        .collect()
}

/// The files below `directory`, and links to files, with their paths from there. Links to
/// directories are not followed.
fn walk(directory: &Path, prefix: &str, files: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        // A name that is no text cannot be named by a pattern.
        if let Ok(name) = entry.file_name().into_string() {
            let path = format!("{prefix}{name}");
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), &format!("{path}/"), files)?;
            } else if fs::metadata(entry.path()).is_ok_and(|to| to.is_file()) {
                files.push(path);
            }
        }
    }
    Ok(())
}

fn sum_of(path: &Path) -> io::Result<Sum> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hash.finalize().into()),
            read => hash.update(&buffer[..read]),
        }
    }
}

fn on_host(workspace: &Path, filters: &[Filter]) -> io::Result<Vec<Sum>> {
    let mut files = Vec::new();
    walk(workspace, "", &mut files)?;
    select(filters, files)
        .iter()
        .map(|file| sum_of(&workspace.join(file)))
        .collect()
}

/// A line of `sha256sum`.
fn parse_sum(line: &str) -> Option<Sum> {
    // A name with a backslash or a line break is marked with a backslash in front.
    let hex = line.strip_prefix('\\').unwrap_or(line).get(..64)?;
    let mut sum = [0; 32];
    for (at, byte) in sum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    Some(sum)
}

async fn in_container(
    container: &Container,
    workspace: &Path,
    filters: &[Filter],
) -> io::Result<Vec<Sum>> {
    let failed = |what: &str| io::Error::other(format!("`{what}` failed in the container"));
    let find = [
        "find", ".", "(", "-type", "f", "-o", "(", "-type", "l", "-exec", "test", "-f", "{}", ";",
        ")", ")", "-print",
    ]
    .map(str::to_owned);
    let (code, lines) = container.output(&find, workspace).await?;
    if code != 0 {
        return Err(failed("find"));
    }
    let files = lines
        .iter()
        .filter_map(|line| line.strip_prefix("./"))
        .map(str::to_owned)
        .collect();
    let mut sums = Vec::new();
    for batch in select(filters, files).chunks(BATCH) {
        let mut command = vec!["sha256sum".to_owned()];
        command.extend(batch.iter().map(|file| format!("./{file}")));
        let (code, lines) = container.output(&command, workspace).await?;
        let read: Option<Vec<Sum>> = lines.iter().map(|line| parse_sum(line)).collect();
        match read {
            Some(read) if code == 0 && read.len() == batch.len() => sums.extend(read),
            _ => return Err(failed("sha256sum")),
        }
    }
    Ok(sums)
}

/// Empty without a file.
fn combine(sums: &[Sum]) -> String {
    if sums.is_empty() {
        return String::new();
    }
    let mut hex = String::new();
    for byte in Sha256::digest(sums.concat()) {
        // Writing to a `String` does not fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// What `hashFiles(patterns)` comes to in `workspace`.
pub(super) async fn hash_files(
    environment: &Environment,
    workspace: &Path,
    patterns: &[String],
) -> io::Result<String> {
    if patterns
        .first()
        .is_some_and(|first| first.starts_with("--"))
    {
        return Err(io::Error::other(
            "options of `hashFiles` are not supported yet",
        ));
    }
    let root = workspace.display().to_string();
    let filters: Vec<Filter> = patterns
        .iter()
        .flat_map(|argument| argument.lines())
        .filter_map(|line| Filter::parse(line, &root).transpose())
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    let sums = async {
        match environment {
            Environment::Host => {
                let workspace = PathBuf::from(workspace);
                task::spawn_blocking(move || on_host(&workspace, &filters)).await?
            }
            Environment::Container(container) => in_container(container, workspace, &filters).await,
        }
    };
    let sums = time::timeout(LIMIT, sums).await??;
    Ok(combine(&sums))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(patterns: &[&str], files: &[&str]) -> Vec<String> {
        let filters: Vec<Filter> = patterns
            .iter()
            .filter_map(|line| Filter::parse(line, "/w").unwrap())
            .collect();
        select(
            &filters,
            files.iter().map(|&file| file.to_owned()).collect(),
        )
    }

    #[test]
    fn matches_as_github_does() {
        let files = ["Cargo.lock", "a/Cargo.lock", "a/b/c.txt", ".d/e", "a-b"];
        for (patterns, expected) in [
            (&["**/Cargo.lock"][..], &["Cargo.lock", "a/Cargo.lock"][..]),
            (&["*.lock"], &["Cargo.lock"]),
            (&["a"], &["a/Cargo.lock", "a/b/c.txt"]),
            (&["./a/b/"], &["a/b/c.txt"]),
            (&["a/b/c.txt/"], &[]),
            (&["/w/a/**"], &["a/Cargo.lock", "a/b/c.txt"]),
            (&["/elsewhere/**", "# a", ""], &[]),
            (&["**", "!a", "! **/e"], &["Cargo.lock", "a-b"]),
            (
                &["a/**", "!**/*.lock", "a/Cargo.lock"],
                &["a/Cargo.lock", "a/b/c.txt"],
            ),
            (&["a**"], &["a/Cargo.lock", "a/b/c.txt", "a-b"]),
            (&[".d/?"], &[".d/e"]),
        ] {
            assert_eq!(selected(patterns, &files), expected, "{patterns:?}");
        }
    }

    #[test]
    fn takes_the_patterns_in_turn_and_names_by_directory() {
        let files = ["a-b", "a/x", "b/y", "b/a/z"];
        assert_eq!(selected(&["b/**", "a/x"], &files), ["b/a/z", "b/y", "a/x"]);
        assert_eq!(selected(&["b/a/z", "b/*"], &files), ["b/a/z", "b/y"]);
        assert_eq!(selected(&["*"], &files), ["a/x", "a-b", "b/a/z", "b/y"]);
    }

    #[test]
    fn reads_what_sha256sum_writes() {
        let hex = "ab".repeat(32);
        assert_eq!(parse_sum(&format!("{hex}  ./a")), Some([0xab; 32]));
        assert_eq!(parse_sum(&format!("\\{hex}  ./a\\\\b")), Some([0xab; 32]));
        assert_eq!(parse_sum("sha256sum: a: No such file"), None);
        assert_eq!(parse_sum("short"), None);
    }

    #[test]
    fn combines_the_sums() {
        assert_eq!(combine(&[]), "");
        // `printf '' | sha256sum | xxd -r -p | sha256sum`
        let empty = parse_sum("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(
            combine(&[empty.unwrap()]),
            "5df6e0e2761359d30a8275058e299fcc0381534545f55cf43e41983f5d4c9456"
        );
    }
}
