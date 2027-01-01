// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the steps of a job run: on the host or in a container. It knows how to keep files and
//! start scripts there, and nothing about steps.

use std::{
    collections::BTreeMap,
    env,
    error::Error,
    io::{self, Write},
    iter::successors,
    path::Path,
    time::Duration,
};

use bytes::Bytes;
use tar::{Archive, Builder};
use tokio::{
    fs::{self, DirBuilder},
    sync::{mpsc, oneshot},
    task::{self, JoinHandle},
    time,
};
use tracing::warn;

use crate::{
    commands,
    engine::{Command, Credentials, Engine, EngineError, Exec, Image, NetworkOf, Share, Spec},
    process::{Process, Program},
    workflow::Env,
};

use super::extras::Granted;

/// The container that a job is to run in.
#[derive(Clone, Copy)]
pub(super) struct Boxed<'a> {
    pub(super) name: &'a str,
    pub(super) root: &'a Path,
    pub(super) image: &'a str,
    pub(super) platform: Option<&'a str>,
    pub(super) network: Option<&'a str>,
    pub(super) env: &'a Env,
    /// What else the workflow asks for.
    pub(super) granted: &'a Granted,
}

/// How often it is asked whether a command in a container has ended.
const POLL: Duration = Duration::from_millis(100);
/// Where an image sets no `PATH`.
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub(super) enum Environment {
    Host,
    Container(Container),
}

pub(super) struct Container {
    engine: Engine,
    id: String,
    has_bash: bool,
    path: String,
}

/// A script that was started.
pub(super) struct Running {
    /// The lines of stdout and stderr.
    pub(super) output: mpsc::Receiver<String>,
    pub(super) control: Control,
}

/// Waits for and stops a script. On the host, dropping it ends what the script left running.
pub(super) enum Control {
    Host(Process),
    Container {
        succeeded: oneshot::Receiver<io::Result<bool>>,
        engine: Engine,
        container: String,
    },
    /// The container of an action, which ends with what runs in it.
    Action {
        succeeded: oneshot::Receiver<io::Result<bool>>,
        engine: Engine,
        container: String,
    },
    /// The build of the image of an action.
    Build(JoinHandle<bool>),
}

/// The message of an error and of what caused it.
pub(super) fn describe(error: &(dyn Error + 'static)) -> String {
    successors(Some(error), |&cause| cause.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

fn failed(error: EngineError) -> io::Error {
    io::Error::other(describe(&error))
}

/// The most that the files for the build of an image may take.
const LARGEST_CONTEXT: usize = 256 * 1024 * 1024;

/// Takes no more than `room` bytes.
struct Bounded {
    bytes: Vec<u8>,
    room: usize,
}

impl Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.room - self.bytes.len() {
            return Err(io::Error::other("the files of the action are too large"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A tar archive of what is in `directory`, of at most `largest` bytes.
fn pack(directory: &Path, largest: usize) -> io::Result<Bytes> {
    let mut builder = Builder::new(Bounded {
        bytes: Vec::new(),
        room: largest,
    });
    builder.follow_symlinks(false);
    builder.append_dir_all("", directory)?;
    let mut archive = builder.into_inner()?;
    archive.flush()?;
    Ok(archive.bytes.into())
}

/// Runs a command in a container and waits for its exit code.
async fn run(engine: &Engine, container: &str, arguments: &[&str]) -> Result<i64, EngineError> {
    let arguments: Vec<String> = arguments.iter().map(|&part| part.to_owned()).collect();
    let command = Command {
        arguments: &arguments,
        env: &BTreeMap::new(),
        directory: None,
        user: None,
    };
    let Exec { id, mut output } = engine.exec(container, &command).await?;
    while output.recv().await.is_some() {}
    wait_for(engine, &id).await
}

pub(super) async fn wait_for(engine: &Engine, exec: &str) -> Result<i64, EngineError> {
    loop {
        if let Some(code) = engine.exit_code(exec).await? {
            return Ok(code);
        }
        time::sleep(POLL).await;
    }
}

impl Container {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// The image, pulled if the engine lacks it.
    pub(super) async fn image(
        engine: &Engine,
        image: &str,
        platform: Option<&str>,
        credentials: Option<&Credentials>,
        said: Option<&mpsc::Sender<String>>,
    ) -> Result<Image, EngineError> {
        if let Some(known) = engine.image(image).await? {
            return Ok(known);
        }
        engine.pull(image, platform, credentials, said).await?;
        Ok(engine.image(image).await?.unwrap_or_default())
    }

    /// Starts the container `name` from `image`. The directory of the job, `root`, is a volume in
    /// it, which the containers of actions share.
    pub(super) async fn start(
        engine: Engine,
        Boxed {
            name,
            root,
            image,
            platform,
            network,
            env,
            granted,
        }: Boxed<'_>,
    ) -> Result<Self, EngineError> {
        let known = Self::image(&engine, image, platform, None, None).await?;
        let own = env.get("PATH").map(String::as_str);
        let image_path = known.env.iter().find_map(|line| line.strip_prefix("PATH="));
        let path = own.or(image_path).unwrap_or(DEFAULT_PATH).to_owned();
        // A runner that was killed may have left it.
        engine.remove(name).await?;
        // Ends at once when the container is stopped.
        let wait = "trap 'exit 0' TERM; while :; do sleep 86400 & wait $!; done";
        let entrypoint = ["/bin/sh", "-c", wait].map(str::to_owned);
        let root = root.display().to_string();
        let spec = Spec {
            image,
            entrypoint: Some(&entrypoint),
            arguments: &[],
            env,
            directory: None,
            share: Share::Volume(&root),
            network: network.map(|name| NetworkOf { name, alias: None }),
            ports: &[],
            health: granted.health.as_ref(),
            extras: Some(&granted.extras),
        };
        let id = engine.create(name, &spec, platform).await?;
        engine.start(&id).await?;
        // A new volume belongs to `root`, and the image may run as another user.
        let open = ["chmod", "1777", &root].map(str::to_owned);
        let command = Command {
            arguments: &open,
            env: &BTreeMap::new(),
            directory: None,
            user: Some("0"),
        };
        let Exec {
            id: opened,
            mut output,
        } = engine.exec(&id, &command).await?;
        while output.recv().await.is_some() {}
        wait_for(&engine, &opened).await?;
        let has_bash = run(&engine, &id, &["/bin/sh", "-c", "command -v bash"]).await? == 0;
        Ok(Self {
            engine,
            id,
            has_bash,
            path,
        })
    }
}

impl Environment {
    /// The `PATH` of a step that sets none, to which steps add directories.
    pub(super) fn path(&self) -> Option<String> {
        match self {
            Self::Host => env::var("PATH").ok(),
            Self::Container(container) => Some(container.path.clone()),
        }
    }

    /// Creates empty directories that other users of the machine cannot open.
    pub(super) async fn create_directories(
        &self,
        root: &Path,
        directories: &[&Path],
    ) -> io::Result<()> {
        match self {
            Self::Host => {
                match fs::remove_dir_all(root).await {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
                let mut builder = DirBuilder::new();
                builder.recursive(true).mode(0o700);
                for directory in directories {
                    builder.create(directory).await?;
                }
                Ok(())
            }
            Self::Container(Container { engine, id, .. }) => {
                let names: Vec<_> = directories.iter().map(|d| d.to_string_lossy()).collect();
                let mut arguments = vec!["mkdir", "-p"];
                arguments.extend(names.iter().map(AsRef::as_ref));
                match run(engine, id, &arguments).await.map_err(failed)? {
                    0 => Ok(()),
                    code => Err(io::Error::other(format!("mkdir ended with {code}"))),
                }
            }
        }
    }

    /// Unpacks a tar archive into `directory`, which is created.
    pub(super) async fn unpack(&self, directory: &Path, archive: Bytes) -> io::Result<()> {
        match self {
            Self::Host => {
                fs::create_dir_all(directory).await?;
                let directory = directory.to_path_buf();
                task::spawn_blocking(move || Archive::new(archive.as_ref()).unpack(directory))
                    .await?
            }
            Self::Container(Container { engine, id, .. }) => {
                let name = directory.to_string_lossy();
                match run(engine, id, &["mkdir", "-p", &name])
                    .await
                    .map_err(failed)?
                {
                    0 => engine.extract(id, directory, archive).await.map_err(failed),
                    code => Err(io::Error::other(format!("mkdir ended with {code}"))),
                }
            }
        }
    }

    /// A tar archive of what is in `directory`.
    pub(super) async fn pack(&self, directory: &Path) -> io::Result<Bytes> {
        match self {
            Self::Host => {
                let directory = directory.to_path_buf();
                task::spawn_blocking(move || pack(&directory, LARGEST_CONTEXT)).await?
            }
            Self::Container(Container { engine, id, .. }) => engine
                .read_directory(id, directory, LARGEST_CONTEXT)
                .await
                .map_err(failed),
        }
    }

    /// Writes a file that the runner fills.
    pub(super) async fn write(&self, path: &Path, content: &str) -> io::Result<()> {
        self.put(path, content, 0o644).await
    }

    /// Creates an empty file that a step fills, whatever user it runs as.
    pub(super) async fn create_file(&self, path: &Path) -> io::Result<()> {
        self.put(path, "", 0o666).await
    }

    async fn put(&self, path: &Path, content: &str, mode: u32) -> io::Result<()> {
        match self {
            // The directory keeps other users out, so the mode does not matter.
            Self::Host => fs::write(path, content).await,
            Self::Container(Container { engine, id, .. }) => engine
                .write_file(id, path, content.as_bytes(), mode)
                .await
                .map_err(failed),
        }
    }

    /// The content of a file that a step wrote, empty if there is none.
    pub(super) async fn read(&self, path: &Path) -> io::Result<String> {
        match self {
            Self::Host => commands::read_file(path).await,
            Self::Container(Container { engine, id, .. }) => {
                let content = engine.read_file(id, path).await.map_err(failed)?;
                String::from_utf8(content.unwrap_or_default()).map_err(io::Error::other)
            }
        }
    }

    /// Starts `program`.
    pub(super) async fn start(
        &self,
        program: Program<'_>,
        directory: &Path,
        env: &Env,
    ) -> io::Result<Running> {
        match self {
            Self::Host => {
                let (process, output) = Process::start(program, directory, env)?;
                Ok(Running {
                    output,
                    control: Control::Host(process),
                })
            }
            Self::Container(container) => container.exec(program, directory, env).await,
        }
    }

    /// Removes the directory of the job, or the container that holds it.
    pub(super) async fn remove(&self, root: &Path) -> io::Result<()> {
        match self {
            Self::Host => fs::remove_dir_all(root).await,
            Self::Container(Container { engine, id, .. }) => {
                engine.remove(id).await.map_err(failed)
            }
        }
    }
}

impl Container {
    /// Runs a command in `directory` to its end, and returns its exit code and what it wrote.
    pub(super) async fn output(
        &self,
        arguments: &[String],
        directory: &Path,
    ) -> io::Result<(i64, Vec<String>)> {
        let directory = directory.display().to_string();
        let command = Command {
            arguments,
            env: &BTreeMap::new(),
            directory: Some(&directory),
            user: None,
        };
        let mut exec = self.engine.exec(&self.id, &command).await.map_err(failed)?;
        let mut lines = Vec::new();
        while let Some(line) = exec.output.recv().await {
            lines.push(line);
        }
        let code = wait_for(&self.engine, &exec.id).await.map_err(failed)?;
        Ok((code, lines))
    }

    async fn exec(&self, program: Program<'_>, directory: &Path, env: &Env) -> io::Result<Running> {
        let arguments = match program {
            Program::Script { shell, file } => shell.command(file, self.has_bash),
            Program::Node { file } => vec!["node".to_owned(), file.display().to_string()],
        };
        let directory = directory.display().to_string();
        let command = Command {
            arguments: &arguments,
            env,
            directory: Some(&directory),
            user: None,
        };
        let Exec { id, output } = self.engine.exec(&self.id, &command).await.map_err(failed)?;

        // A task of its own, so that waiting can be interrupted at any time.
        let (sender, succeeded) = oneshot::channel();
        let engine = self.engine.clone();
        tokio::spawn(async move {
            let code = wait_for(&engine, &id).await;
            // Nobody waits any more for a script that was stopped.
            let _ = sender.send(code.map(|code| code == 0).map_err(failed));
        });
        Ok(Running {
            output,
            control: Control::Container {
                succeeded,
                engine: self.engine.clone(),
                container: self.id.clone(),
            },
        })
    }
}

impl Control {
    /// Waits for the script to end, and tells whether it succeeded.
    pub(super) async fn wait(&mut self) -> io::Result<bool> {
        match self {
            Self::Host(process) => Ok(process.wait().await?.success()),
            Self::Container { succeeded, .. } | Self::Action { succeeded, .. } => {
                succeeded.await.map_err(io::Error::other)?
            }
            Self::Build(succeeded) => succeeded.await.map_err(io::Error::other),
        }
    }

    pub(super) async fn stop(&mut self) {
        let stopped = match self {
            Self::Host(process) => {
                process.stop().await;
                return;
            }
            // The API cannot end a single command. A restart ends all of them and keeps the
            // files, so that steps can still clean up.
            Self::Container {
                engine, container, ..
            } => engine.restart(container).await,
            Self::Action {
                engine, container, ..
            } => engine.kill(container).await,
            // The engine stops a build that nothing listens to.
            Self::Build(build) => {
                build.abort();
                return;
            }
        };
        if let Err(error) = stopped {
            warn!(error = %describe(&error), "cannot stop what the step runs");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs as files, process};

    use super::*;

    #[test]
    fn packs_no_more_than_it_may() {
        let directory = env::temp_dir().join(format!("runner-pack-{}", process::id()));
        files::create_dir_all(&directory).unwrap();
        files::write(directory.join("file"), [1; 4096]).unwrap();

        let whole = pack(&directory, 1 << 20).unwrap();
        let cut = pack(&directory, 1024);

        files::remove_dir_all(&directory).unwrap();
        assert!(whole.len() > 4096);
        assert!(cut.is_err());
    }
}
