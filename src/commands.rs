// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a step tells the runner: workflow commands in its output and environment files.

use std::{io, path::Path};
use tokio::fs;

/// Larger environment files are refused.
const LARGEST_FILE: u64 = 1024 * 1024;

/// The effect of a line of output.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// Goes to the log as it is.
    Keep,
    /// The line is a command for the runner alone.
    Hide,
    /// Text that must not show in the log from now on.
    Mask(String),
    /// A value that the other programs of an action get.
    SaveState(String, String),
    /// A command of GitHub Actions that Forgejo ignores.
    Ignored(&'static str),
}

/// Reads the `::command::` lines of one step.
#[derive(Debug, Default)]
pub struct Commands {
    /// Commands are off until this one.
    resume: Option<String>,
}

impl Commands {
    pub fn read(&mut self, line: &str) -> Line {
        let Some((head, data)) = line
            .strip_prefix("::")
            .and_then(|rest| rest.split_once("::"))
        else {
            return Line::Keep;
        };
        let name = head.split(' ').next().unwrap_or_default();
        if let Some(resume) = &self.resume {
            if name == resume {
                self.resume = None;
                return Line::Hide;
            }
            return Line::Keep;
        }
        match name {
            "add-mask" => Line::Mask(unescape(data)),
            "stop-commands" if !data.is_empty() => {
                self.resume = Some(data.to_owned());
                Line::Hide
            }
            "debug" => Line::Hide,
            "save-state" => match head.split_once(" name=") {
                Some((_, key)) => Line::SaveState(unescape(key), unescape(data)),
                None => Line::Keep,
            },
            "set-env" => Line::Ignored("set-env"),
            "set-output" => Line::Ignored("set-output"),
            "add-path" => Line::Ignored("add-path"),
            // Such as errors, warnings and groups, which Forgejo shows itself.
            _ => Line::Keep,
        }
    }
}

fn unescape(data: &str) -> String {
    // The percent sign comes last, so that it does not form new escapes.
    data.replace("%0D", "\r")
        .replace("%0A", "\n")
        .replace("%25", "%")
}

/// Reads an environment file: lines of `name=value`, or `name<<END`, the value and `END`.
///
/// # Errors
///
/// Fails if a line is neither, or a value is not ended.
pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.is_empty() {
            continue;
        }
        let equals = line.find('=');
        let heredoc = line
            .find("<<")
            .filter(|at| equals.is_none_or(|equals| *at < equals));
        let (name, value) = if let Some(at) = heredoc {
            let (name, end) = (&line[..at], &line[at + 2..]);
            let mut value = Vec::new();
            loop {
                match lines.next() {
                    Some(line) if line == end => break,
                    Some(line) => value.push(line),
                    None => return Err(format!("the value of {name:?} is not ended")),
                }
            }
            (name, value.join("\n"))
        } else if let Some(at) = equals {
            (&line[..at], line[at + 1..].to_owned())
        } else {
            // The line could be a secret, so it is not repeated.
            return Err("a line is neither `name=value` nor `name<<END`".to_owned());
        };
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err("a name or value is not allowed".to_owned());
        }
        pairs.push((name.to_owned(), value));
    }
    Ok(pairs)
}

/// The content of an environment file that a step wrote.
///
/// # Errors
///
/// Fails if it is no longer a plain file, is too large or cannot be read.
pub async fn read_file(path: &Path) -> io::Result<String> {
    let metadata = match fs::symlink_metadata(path).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        metadata => metadata?,
    };
    // Opening a pipe that a step put here would block for ever.
    if !metadata.is_file() || metadata.len() > LARGEST_FILE {
        return Err(io::Error::other("not a file of at most 1 MiB"));
    }
    fs::read_to_string(path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_commands() {
        let mut commands = Commands::default();
        for (line, effect) in [
            ("plain", Line::Keep),
            ("::add-mask::a%0Ab%2525", Line::Mask("a\nb%25".to_owned())),
            ("::debug::x", Line::Hide),
            ("::set-output name=a::b", Line::Ignored("set-output")),
            (
                "::save-state name=a::b%0Ac",
                Line::SaveState("a".to_owned(), "b\nc".to_owned()),
            ),
            ("::save-state::b", Line::Keep),
            ("::set-env name=a::b", Line::Ignored("set-env")),
            ("::add-path::/x", Line::Ignored("add-path")),
            ("::warning file=a::b", Line::Keep),
            ("::stop-commands::token", Line::Hide),
            ("::add-mask::shown", Line::Keep),
            ("::token::", Line::Hide),
            ("::add-mask::x", Line::Mask("x".to_owned())),
        ] {
            assert_eq!(commands.read(line), effect, "{line}");
        }
    }

    #[tokio::test]
    async fn reads_only_small_plain_files() {
        let directory = std::env::temp_dir().join(format!("runner-env-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let large = directory.join("large");
        std::fs::write(&large, vec![b'a'; 2 * 1024 * 1024]).unwrap();

        assert_eq!(read_file(&directory.join("none")).await.unwrap(), "");
        assert!(read_file(&large).await.is_err());
        assert!(read_file(&directory).await.is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn reads_environment_files() {
        let pairs = parse_env("a=1=2\n\nb<<END\nx\ny=z\nEND\nc=\nd=<<\n").unwrap();
        let pairs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [("a", "1=2"), ("b", "x\ny=z"), ("c", ""), ("d", "<<")]
        );
        for wrong in ["nothing", "a<<END\nx", "=x", "a=\0"] {
            assert!(parse_env(wrong).is_err(), "{wrong:?}");
        }
    }
}
