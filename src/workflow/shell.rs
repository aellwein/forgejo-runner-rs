// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `shell` of a `run` step: the command that runs the file of its script.

use std::{borrow::Cow, path::Path};

/// Stands for the file of the script in a command.
const FILE: &str = "{0}";
const BASH: &[&str] = &[
    "bash",
    "--noprofile",
    "--norc",
    "-e",
    "-o",
    "pipefail",
    FILE,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    /// `bash` if there is one, `sh` otherwise.
    Default,
    Bash,
    Sh,
    Pwsh,
    Powershell,
    Python,
    Node,
    /// A command of the workflow, in words of which at least one holds `{0}`.
    Custom(Vec<String>),
}

impl Shell {
    /// Reads a `shell`. `None` if it is none that can be run.
    #[must_use]
    pub fn parse(written: &str) -> Option<Self> {
        Some(match written {
            "bash" => Self::Bash,
            "sh" => Self::Sh,
            "pwsh" => Self::Pwsh,
            "powershell" => Self::Powershell,
            "python" => Self::Python,
            "node" => Self::Node,
            custom => {
                let words = shlex::split(custom)?;
                let takes_the_file = words.iter().any(|word| word.contains(FILE));
                return takes_the_file.then_some(Self::Custom(words));
            }
        })
    }

    /// The program and its arguments that run the script in `file`. `has_bash` says whether
    /// there is a `bash` where the script runs.
    #[must_use]
    pub fn command(&self, file: &Path, has_bash: bool) -> Vec<String> {
        let file = file.display().to_string();
        let words: &[&str] = match self {
            Self::Default if has_bash => BASH,
            Self::Default | Self::Sh => &["sh", "-e", FILE],
            Self::Bash => BASH,
            Self::Pwsh => &["pwsh", "-command", ". '{0}'"],
            Self::Powershell => &["powershell", "-command", ". '{0}'"],
            Self::Python => &["python", FILE],
            Self::Node => &["node", FILE],
            Self::Custom(words) => {
                return words.iter().map(|word| word.replace(FILE, &file)).collect();
            }
        };
        // PowerShell reads the file name in quotes, where two stand for one.
        let file = match self {
            Self::Pwsh | Self::Powershell => file.replace('\'', "''"),
            _ => file,
        };
        words.iter().map(|word| word.replace(FILE, &file)).collect()
    }

    /// What the name of the file of a script ends with, as some shells go by it.
    #[must_use]
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Pwsh | Self::Powershell => ".ps1",
            Self::Python => ".py",
            Self::Node => ".js",
            Self::Default | Self::Bash | Self::Sh | Self::Custom(_) => "",
        }
    }

    /// The content of the file of the script `text`.
    #[must_use]
    pub fn script<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match self {
            // As GitHub does, so that a script fails with what fails in it.
            Self::Pwsh | Self::Powershell => Cow::Owned(format!(
                "$ErrorActionPreference = 'stop'\n{text}\n\
                 if ((Test-Path -LiteralPath variable:/LASTEXITCODE)) {{ exit $LASTEXITCODE }}\n"
            )),
            _ => Cow::Borrowed(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(shell: &str, file: &str, has_bash: bool) -> Vec<String> {
        let shell = Shell::parse(shell).unwrap();
        shell.command(Path::new(file), has_bash)
    }

    #[test]
    fn runs_each_shell_as_github_does() {
        for (shell, expected) in [
            (
                "bash",
                &[
                    "bash",
                    "--noprofile",
                    "--norc",
                    "-e",
                    "-o",
                    "pipefail",
                    "/s",
                ][..],
            ),
            ("sh", &["sh", "-e", "/s"]),
            ("pwsh", &["pwsh", "-command", ". '/s'"]),
            ("powershell", &["powershell", "-command", ". '/s'"]),
            ("python", &["python", "/s"]),
            ("node", &["node", "/s"]),
            ("perl -w {0}", &["perl", "-w", "/s"]),
            (
                "env 'A B=1' x --file={0}",
                &["env", "A B=1", "x", "--file=/s"],
            ),
        ] {
            assert_eq!(command(shell, "/s", true), expected, "{shell}");
        }
        assert_eq!(command("pwsh", "/a'b", true)[2], ". '/a''b'");
    }

    #[test]
    fn takes_sh_where_there_is_no_bash() {
        let file = Path::new("/s");

        assert_eq!(Shell::Default.command(file, false), ["sh", "-e", "/s"]);
        assert_eq!(Shell::Default.command(file, true)[0], "bash");
    }

    #[test]
    fn refuses_what_it_cannot_run() {
        for shell in ["", "cmd", "perl", "perl {1}", "'{0}", "${{ inputs.shell }}"] {
            assert_eq!(Shell::parse(shell), None, "{shell}");
        }
    }

    #[test]
    fn prepares_the_scripts_of_powershell_alone() {
        let script = Shell::Pwsh.script("x");

        assert!(script.starts_with("$ErrorActionPreference = 'stop'\nx\n"));
        assert!(script.contains("exit $LASTEXITCODE"));
        assert_eq!(Shell::Python.script("x"), "x");
        assert_eq!(Shell::Pwsh.extension(), ".ps1");
        assert_eq!(Shell::Python.extension(), ".py");
        assert_eq!(Shell::Bash.extension(), "");
    }
}
