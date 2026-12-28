// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! A script running on the host, in a process group of its own.

use std::{
    env,
    io::{self, BufRead, BufReader, PipeReader, Read},
    path::Path,
    process::{ExitStatus, Stdio},
    thread::Builder,
    time::Duration,
};

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::{
    process::{Child, Command},
    sync::mpsc,
    time,
};

use crate::workflow::{Env, Shell};

/// Longer lines are split.
const LONGEST_LINE: u64 = 64 * 1024;
/// How long a stopped process group has to end before it is killed.
const GRACE: Duration = Duration::from_secs(5);
/// Variables of the runner that scripts get. Nothing else is passed on, so that they do not see
/// the token.
const INHERITED: [&str; 8] = [
    "PATH", "HOME", "USER", "SHELL", "LANG", "LC_ALL", "TMPDIR", "TZ",
];

/// What a step runs.
#[derive(Debug, Clone, Copy)]
pub enum Program<'a> {
    /// The script in `file`.
    Script { shell: Shell, file: &'a Path },
    /// The JavaScript in `file`, with the `node` on the `PATH` of the step.
    Node { file: &'a Path },
}

/// A program and what it leaves running. Its process group is killed when this is dropped.
#[derive(Debug)]
pub struct Process {
    child: Child,
    group: Option<Pid>,
}

impl Process {
    /// Starts `program`. The receiver gets the lines of stdout and stderr,
    /// in the order they were written.
    ///
    /// # Errors
    ///
    /// Fails if the program cannot be started.
    pub fn start(
        program: Program<'_>,
        directory: &Path,
        env: &Env,
    ) -> io::Result<(Self, mpsc::Receiver<String>)> {
        let (mut command, file) = match program {
            Program::Script { shell, file } => (interpreter(shell), file),
            Program::Node { file } => (Command::new("node"), file),
        };
        // One pipe for both streams keeps their lines in order.
        let (reader, writer) = io::pipe()?;
        command
            .arg(file)
            .current_dir(directory)
            .env_clear()
            .envs(
                INHERITED
                    .iter()
                    .filter_map(|name| Some((name, env::var_os(name)?))),
            )
            .envs(env)
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .process_group(0)
            .kill_on_drop(true);
        let child = command.spawn()?;
        // The command holds the writing end, which must close for the output to end.
        drop(command);

        let group = child
            .id()
            .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?));
        let (lines, output) = mpsc::channel(1024);
        // Reading blocks, and a script can leave the pipe open for ever: a thread of its own
        // does not hold up the runtime.
        Builder::new()
            .name("step-output".to_owned())
            .spawn(move || read_lines(reader, &lines))?;

        Ok((Self { child, group }, output))
    }

    /// Waits for the script to end.
    ///
    /// # Errors
    ///
    /// Fails if the process cannot be waited for.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Asks the process group to end, and kills it if it does not.
    pub async fn stop(&mut self) {
        self.signal(Signal::TERM);
        if time::timeout(GRACE, self.child.wait()).await.is_err() {
            self.signal(Signal::KILL);
            // Nothing is left to do if even this fails.
            let _ = self.child.wait().await;
        }
    }

    fn signal(&self, signal: Signal) {
        if let Some(group) = self.group {
            // Fails if the group has ended already.
            let _ = kill_process_group(group, signal);
        }
    }
}

impl Drop for Process {
    /// Ends what the script left running in the background.
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

fn interpreter(shell: Shell) -> Command {
    match shell {
        Shell::Default if on_path("bash") => bash(),
        Shell::Default | Shell::Sh => {
            let mut command = Command::new("sh");
            command.arg("-e");
            command
        }
        Shell::Bash => bash(),
    }
}

fn bash() -> Command {
    let mut command = Command::new("bash");
    command.args(["--noprofile", "--norc", "-e", "-o", "pipefail"]);
    command
}

fn on_path(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

fn read_lines(reader: PipeReader, lines: &mpsc::Sender<String>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut wanted = true;
    loop {
        line.clear();
        match (&mut reader)
            .take(LONGEST_LINE)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']).to_owned();
        // Once nobody listens, what is left running can still write without failing.
        wanted = wanted && lines.blocking_send(text).is_ok();
    }
}
