// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! Configuration from environment variables, such as those filled from a Kubernetes secret.

use std::{env, fmt, fs, io, num::NonZeroUsize, path::PathBuf, str::FromStr, time::Duration};

use glob::PatternError;
use reqwest::header::HeaderValue;
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use crate::{
    cache,
    engine::{Address, AddressError, Engine, Tls, TlsError},
    label::{Label, LabelError},
    volumes::AllowedVolumes,
    workflow::Env,
};

pub const URL: &str = "FORGEJO_INSTANCE_URL";
pub const UUID: &str = "FORGEJO_RUNNER_UUID";
pub const TOKEN: &str = "FORGEJO_RUNNER_TOKEN";
pub const TOKEN_FILE: &str = "FORGEJO_RUNNER_TOKEN_FILE";
pub const LABELS: &str = "FORGEJO_RUNNER_LABELS";
pub const FETCH_INTERVAL: &str = "FORGEJO_RUNNER_FETCH_INTERVAL";
pub const CAPACITY: &str = "FORGEJO_RUNNER_CAPACITY";
pub const WORK_DIR: &str = "FORGEJO_RUNNER_WORK_DIR";
pub const TIMEOUT: &str = "FORGEJO_RUNNER_TIMEOUT";
pub const SHUTDOWN_TIMEOUT: &str = "FORGEJO_RUNNER_SHUTDOWN_TIMEOUT";
pub const ENGINE: &str = "FORGEJO_RUNNER_DOCKER_HOST";
pub const CACHE_DIR: &str = "FORGEJO_RUNNER_CACHE_DIR";
pub const CACHE_SIZE: &str = "FORGEJO_RUNNER_CACHE_SIZE";
pub const CACHE_HOST: &str = "FORGEJO_RUNNER_CACHE_HOST";
/// Patterns for the volumes and directories that workflows may mount, separated by commas.
pub const VALID_VOLUMES: &str = "FORGEJO_RUNNER_VALID_VOLUMES";
/// Starts the names of the variables that every job gets: what follows is the name in the job.
pub const JOB_ENV: &str = "FORGEJO_RUNNER_ENV_";
/// What other tools use, so it counts if `ENGINE` is not set.
pub const DOCKER_HOST: &str = "DOCKER_HOST";
/// The directory of the certificates for an engine on TCP, as other tools know it.
pub const DOCKER_CERT_PATH: &str = "DOCKER_CERT_PATH";

const DEFAULT_FETCH_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_ENGINE: &str = "unix:///var/run/docker.sock";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
/// In MiB.
const DEFAULT_CACHE_SIZE: u64 = 10 * 1024;

/// The address of a Forgejo instance: an http or https URL with a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerUrl(Url);

impl ServerUrl {
    /// Whether requests, and with them the token, are encrypted.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.0.scheme() == "https"
    }

    /// The URL of `path` below the instance, which may itself live below a path.
    pub(crate) fn join(&self, path: &str) -> String {
        format!("{}/{path}", self.0.as_str().trim_end_matches('/'))
    }
}

impl FromStr for ServerUrl {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Url::parse(text)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .map(Self)
            .ok_or(ConfigError::Url)
    }
}

/// The secret of the runner, fit to be sent as a header. Its `Debug` form does not show it.
#[derive(Clone)]
pub struct Token(HeaderValue);

impl Token {
    pub(crate) fn header(&self) -> HeaderValue {
        self.0.clone()
    }
}

impl FromStr for Token {
    type Err = ConfigError;

    fn from_str(secret: &str) -> Result<Self, Self::Err> {
        let mut value = HeaderValue::from_str(secret).map_err(|_| ConfigError::Token)?;
        value.set_sensitive(true);
        Ok(Self(value))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token([redacted])")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub url: ServerUrl,
    pub uuid: Uuid,
    pub token: Token,
    pub labels: Vec<Label>,
    /// The pause between asking for tasks.
    pub fetch_interval: Duration,
    /// How many jobs run at once.
    pub capacity: NonZeroUsize,
    /// Holds the workspaces of running jobs.
    pub work_dir: PathBuf,
    /// The longest a job may run.
    pub timeout: Duration,
    /// How long running jobs may go on once the runner is told to stop, before they are cancelled.
    pub shutdown_timeout: Duration,
    /// The container engine.
    pub engine: Engine,
    /// The cache of `actions/cache`. `None` if it is switched off.
    pub cache: Option<cache::Options>,
    /// The variables that every job gets.
    pub job_env: Env,
    /// What the containers of workflows may mount.
    pub valid_volumes: AllowedVolumes,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} is not set")]
    Missing(&'static str),
    #[error("set either {TOKEN} or {TOKEN_FILE}, not both")]
    TwoTokens,
    #[error("cannot read the token file {path}")]
    TokenFile { path: PathBuf, source: io::Error },
    #[error("{URL} must be an http or https URL")]
    Url,
    #[error("{UUID} is not a UUID")]
    Uuid(#[from] uuid::Error),
    #[error("the token holds characters that cannot be sent")]
    Token,
    #[error("{0} must be a number of seconds, at least 1")]
    Seconds(&'static str),
    #[error("{SHUTDOWN_TIMEOUT} must be a number of seconds, 0 for no time")]
    ShutdownTimeout,
    #[error("{CAPACITY} must be a number of jobs, at least 1")]
    Capacity,
    #[error("{WORK_DIR} must be an absolute path")]
    WorkDir,
    #[error("{ENGINE} or {DOCKER_HOST} is {0}")]
    Engine(#[from] AddressError),
    #[error("{DOCKER_CERT_PATH} cannot be used")]
    Certificates(#[from] TlsError),
    #[error(
        "the engine at {0} is reached over a network without TLS, so that anyone there could \
         control it; set {DOCKER_CERT_PATH}"
    )]
    Exposed(Address),
    #[error("{CACHE_SIZE} must be a number of MiB, or 0 for no cache")]
    CacheSize,
    #[error("{CACHE_DIR} must be an absolute path")]
    CacheDir,
    #[error(
        "{JOB_ENV}{0} cannot be used: a job variable needs a name, and those that start with \
         GITHUB_ or FORGEJO_ are set by the runner"
    )]
    JobVariable(String),
    #[error("{VALID_VOLUMES} holds a pattern that cannot be read")]
    ValidVolumes(#[from] PatternError),
    #[error(transparent)]
    Label(#[from] LabelError),
}

impl Config {
    /// Reads the configuration through `lookup`, which returns the value of a variable.
    ///
    /// # Errors
    ///
    /// Fails if a variable is missing or invalid, or the token file cannot be read.
    pub fn load(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let require = |name: &'static str| get(name).ok_or(ConfigError::Missing(name));

        let url = require(URL)?.parse()?;
        let uuid = require(UUID)?.parse()?;
        let token = match (get(TOKEN), get(TOKEN_FILE).map(PathBuf::from)) {
            (Some(_), Some(_)) => return Err(ConfigError::TwoTokens),
            (Some(token), None) => token.parse()?,
            (None, Some(path)) => fs::read_to_string(&path)
                .map_err(|source| ConfigError::TokenFile { path, source })?
                .trim()
                .parse()?,
            (None, None) => return Err(ConfigError::Missing(TOKEN)),
        };
        let labels = require(LABELS)?
            .split(',')
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::parse)
            .collect::<Result<Vec<Label>, _>>()?;
        if labels.is_empty() {
            return Err(ConfigError::Missing(LABELS));
        }

        let seconds = |name: &'static str, default| match get(name) {
            Some(seconds) => seconds
                .parse()
                .ok()
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs)
                .ok_or(ConfigError::Seconds(name)),
            None => Ok(default),
        };
        let fetch_interval = seconds(FETCH_INTERVAL, DEFAULT_FETCH_INTERVAL)?;
        let timeout = seconds(TIMEOUT, DEFAULT_TIMEOUT)?;
        let shutdown_timeout = match get(SHUTDOWN_TIMEOUT) {
            Some(seconds) => seconds
                .parse()
                .map(Duration::from_secs)
                .map_err(|_| ConfigError::ShutdownTimeout)?,
            None => Duration::ZERO,
        };
        let capacity = match get(CAPACITY) {
            Some(jobs) => jobs.parse().map_err(|_| ConfigError::Capacity)?,
            None => NonZeroUsize::MIN,
        };
        let work_dir =
            get(WORK_DIR).map_or_else(|| env::temp_dir().join("forgejo-runner"), PathBuf::from);
        if !work_dir.is_absolute() {
            return Err(ConfigError::WorkDir);
        }
        let engine = get(ENGINE)
            .or_else(|| get(DOCKER_HOST))
            .unwrap_or_else(|| DEFAULT_ENGINE.to_owned());
        let address: Address = engine.parse()?;
        let certificates = get(DOCKER_CERT_PATH).map(PathBuf::from);
        let engine = match (&address, certificates) {
            (Address::Tcp(_), Some(directory)) => {
                Engine::new(address).with_tls(Tls::load(&directory)?)
            }
            _ if address.is_remote() => return Err(ConfigError::Exposed(address)),
            _ => Engine::new(address),
        };
        let size = match get(CACHE_SIZE) {
            Some(size) => size.parse().map_err(|_| ConfigError::CacheSize)?,
            None => DEFAULT_CACHE_SIZE,
        };
        let directory = get(CACHE_DIR).map_or_else(|| work_dir.join("cache"), PathBuf::from);
        if !directory.is_absolute() {
            return Err(ConfigError::CacheDir);
        }
        let cache = (size > 0).then(|| cache::Options {
            directory,
            size: size.saturating_mul(1024 * 1024),
            host: get(CACHE_HOST),
        });

        let valid_volumes = get(VALID_VOLUMES).map_or_else(
            || Ok(AllowedVolumes::default()),
            |patterns| patterns.parse(),
        )?;

        Ok(Self {
            url,
            uuid,
            token,
            labels,
            fetch_interval,
            capacity,
            work_dir,
            timeout,
            shutdown_timeout,
            engine,
            cache,
            job_env: Env::new(),
            valid_volumes,
        })
    }

    /// Takes the variables for jobs from `variables`, the environment of the runner: those whose
    /// names start with [`JOB_ENV`]. Their values are taken as they are.
    ///
    /// # Errors
    ///
    /// Fails if a job variable has no name, or one that only the runner sets.
    pub fn with_job_env(
        mut self,
        variables: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        for (variable, value) in variables {
            let Some(name) = variable.strip_prefix(JOB_ENV) else {
                continue;
            };
            if name.is_empty() || name.starts_with("GITHUB_") || name.starts_with("FORGEJO_") {
                return Err(ConfigError::JobVariable(name.to_owned()));
            }
            self.job_env.insert(name.to_owned(), value);
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const VALID: [(&str, &str); 4] = [
        (URL, "https://forgejo.example.org"),
        (UUID, "c9e50be9-a7c3-4aee-ba35-624c4ff8c519"),
        (TOKEN, "not-a-real-token"),
        (LABELS, "self-hosted:host, docker"),
    ];

    fn load(changes: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut variables: HashMap<&str, &str> = VALID.into_iter().collect();
        variables.extend(changes.iter().copied());
        Config::load(|name| variables.get(name).map(|value| (*value).to_owned()))
    }

    #[test]
    fn loads_a_complete_configuration() {
        let config = load(&[]).unwrap();
        assert_eq!(config.labels.len(), 2);
        assert_eq!(config.token.header(), "not-a-real-token");
    }

    #[test]
    fn reads_the_fetch_interval() {
        assert_eq!(load(&[]).unwrap().fetch_interval, DEFAULT_FETCH_INTERVAL);
        let seven = load(&[(FETCH_INTERVAL, "7")]).unwrap().fetch_interval;
        assert_eq!(seven, Duration::from_secs(7));
        for bad in ["0", "-1", "2s"] {
            assert!(matches!(
                load(&[(FETCH_INTERVAL, bad)]),
                Err(ConfigError::Seconds(FETCH_INTERVAL))
            ));
        }
    }

    #[test]
    fn reads_how_long_jobs_may_go_on_when_stopping() {
        assert_eq!(load(&[]).unwrap().shutdown_timeout, Duration::ZERO);
        for (text, seconds) in [("0", 0), ("1800", 1800)] {
            let read = load(&[(SHUTDOWN_TIMEOUT, text)]).unwrap().shutdown_timeout;
            assert_eq!(read, Duration::from_secs(seconds));
        }
        for bad in ["-1", "30m"] {
            assert!(matches!(
                load(&[(SHUTDOWN_TIMEOUT, bad)]),
                Err(ConfigError::ShutdownTimeout)
            ));
        }
    }

    #[test]
    fn reads_the_number_of_jobs_that_run_at_once() {
        assert_eq!(load(&[]).unwrap().capacity.get(), 1);
        assert_eq!(load(&[(CAPACITY, "4")]).unwrap().capacity.get(), 4);
        for bad in ["0", "-1", "two"] {
            assert!(matches!(
                load(&[(CAPACITY, bad)]),
                Err(ConfigError::Capacity)
            ));
        }
    }

    #[test]
    fn rejects_missing_and_unreadable_values() {
        assert!(matches!(
            load(&[(TOKEN, "")]),
            Err(ConfigError::Missing(TOKEN))
        ));
        assert!(matches!(
            load(&[(TOKEN, ""), (TOKEN_FILE, "/nonexistent/token")]),
            Err(ConfigError::TokenFile { .. })
        ));
        assert!(matches!(
            load(&[(LABELS, "a:lxc")]),
            Err(ConfigError::Label(_))
        ));
    }

    #[test]
    fn tells_whether_the_url_is_encrypted() {
        assert!(load(&[]).unwrap().url.is_encrypted());
        let plain = load(&[(URL, "http://localhost:3000")]).unwrap();
        assert!(!plain.url.is_encrypted());
    }

    #[test]
    fn reads_where_and_how_long_jobs_run() {
        let config = load(&[(WORK_DIR, "/work"), (TIMEOUT, "60")]).unwrap();
        assert_eq!(config.work_dir, PathBuf::from("/work"));
        assert_eq!(config.timeout, Duration::from_secs(60));
        assert_eq!(load(&[]).unwrap().timeout, DEFAULT_TIMEOUT);
        assert!(matches!(
            load(&[(WORK_DIR, "work")]),
            Err(ConfigError::WorkDir)
        ));
    }

    #[test]
    fn sets_up_the_cache() {
        let default = load(&[(WORK_DIR, "/work")]).unwrap().cache.unwrap();
        assert_eq!(default.directory, PathBuf::from("/work/cache"));
        assert_eq!(default.size, DEFAULT_CACHE_SIZE * 1024 * 1024);
        assert_eq!(default.host, None);
        let set = [
            (CACHE_DIR, "/cache"),
            (CACHE_SIZE, "1"),
            (CACHE_HOST, "runner"),
        ];
        let cache = load(&set).unwrap().cache.unwrap();
        assert_eq!(cache.directory, PathBuf::from("/cache"));
        assert_eq!(cache.size, 1024 * 1024);
        assert_eq!(cache.host.as_deref(), Some("runner"));
        assert_eq!(load(&[(CACHE_SIZE, "0")]).unwrap().cache, None);
        assert!(matches!(
            load(&[(CACHE_SIZE, "much")]),
            Err(ConfigError::CacheSize)
        ));
        assert!(matches!(
            load(&[(CACHE_DIR, "here")]),
            Err(ConfigError::CacheDir)
        ));
    }

    #[test]
    fn finds_the_socket_of_the_engine() {
        let engine = |values: &[(&str, &str)]| {
            load(values).map(|config| config.engine.address().to_string())
        };
        assert_eq!(engine(&[]).unwrap(), DEFAULT_ENGINE);
        assert_eq!(engine(&[(DOCKER_HOST, "unix:///a")]).unwrap(), "unix:///a");
        assert_eq!(
            engine(&[(DOCKER_HOST, "unix:///a"), (ENGINE, "tcp://127.0.0.1:1")]).unwrap(),
            "tcp://127.0.0.1:1"
        );
        assert!(matches!(
            engine(&[(ENGINE, "ssh://localhost")]),
            Err(ConfigError::Engine(_))
        ));
    }

    #[test]
    fn takes_the_variables_for_jobs() {
        let with = |variables: &[(&str, &str)]| {
            let variables = variables
                .iter()
                .map(|&(name, value)| (name.to_owned(), value.to_owned()));
            load(&[]).unwrap().with_job_env(variables)
        };
        let config = with(&[
            ("FORGEJO_RUNNER_ENV_HTTP_PROXY", "http://proxy:3128"),
            ("FORGEJO_RUNNER_ENV_EMPTY", ""),
            (TOKEN, "not-a-real-token"),
            ("HOME", "/root"),
        ])
        .unwrap();
        let expected = [("EMPTY", ""), ("HTTP_PROXY", "http://proxy:3128")];
        let expected = expected.map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(config.job_env, Env::from(expected));
        for name in ["", "GITHUB_REF", "FORGEJO_ACTIONS"] {
            let variable = format!("{JOB_ENV}{name}");
            assert!(matches!(
                with(&[(&variable, "x")]),
                Err(ConfigError::JobVariable(refused)) if refused == name
            ));
        }
    }

    #[test]
    fn reads_which_volumes_are_allowed() {
        let allows = |variables: &[(&str, &str)]| {
            load(variables)
                .unwrap()
                .valid_volumes
                .allows("cache:/cache")
        };
        assert!(!allows(&[]));
        assert!(allows(&[(VALID_VOLUMES, "data,cache")]));
        let wrong = load(&[(VALID_VOLUMES, "[")]);
        assert!(matches!(wrong, Err(ConfigError::ValidVolumes(_))));
    }
    #[test]
    fn does_not_show_the_token() {
        assert!(!format!("{:?}", load(&[]).unwrap()).contains("not-a-real-token"));
    }

    #[test]
    fn rejects_bad_values() {
        assert!(matches!(
            load(&[(UUID, " ")]),
            Err(ConfigError::Missing(UUID))
        ));
        assert!(matches!(
            load(&[(URL, "ssh://host")]),
            Err(ConfigError::Url)
        ));
        assert!(matches!(load(&[(UUID, "abc")]), Err(ConfigError::Uuid(_))));
        assert!(matches!(load(&[(TOKEN, "a\nb")]), Err(ConfigError::Token)));
        assert!(matches!(
            load(&[(LABELS, ",")]),
            Err(ConfigError::Missing(LABELS))
        ));
        assert!(matches!(
            load(&[(TOKEN_FILE, "/token")]),
            Err(ConfigError::TwoTokens)
        ));
    }

    #[test]
    fn reads_the_token_from_a_file() {
        let path = std::env::temp_dir().join(format!("runner-token-{}", std::process::id()));
        fs::write(&path, "from-file\n").unwrap();
        let file = path.to_str().unwrap();
        let config = load(&[(TOKEN, ""), (TOKEN_FILE, file)]);
        fs::remove_file(&path).unwrap();
        assert_eq!(config.unwrap().token.header(), "from-file");
    }
}
