# forgejo-runner-rs

[![Crates.io](https://img.shields.io/crates/v/forgejo-runner.svg)](https://crates.io/crates/forgejo-runner)
[![CI](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/aellwein/forgejo-runner-rs/graph/badge.svg?token=2BTkJYWTFO)](https://codecov.io/gh/aellwein/forgejo-runner-rs)
[![Artifact Hub](https://img.shields.io/endpoint?url=https://artifacthub.io/badge/repository/forgejo-runner-rs)](https://artifacthub.io/packages/helm/forgejo-runner-rs/forgejo-runner-rs)
[![License](https://img.shields.io/crates/l/forgejo-runner.svg)](https://github.com/aellwein/forgejo-runner-rs/blob/main/LICENSE)

A [Forgejo Actions](https://forgejo.org/docs/latest/user/actions/) runner written in Rust, rewritten
from [Forgejo Runner](https://code.forgejo.org/forgejo/runner). It is an independent rewrite, not part of
the Forgejo project.

**Status:** it runs `run` steps and JavaScript, composite and Docker actions on the host or in a container,
with `if`, expressions, `hashFiles`, matrices, service containers, step summaries, artifacts, cache and
secrets. Some workflow syntax is not supported yet, see
the [roadmap](#roadmap). A job that needs them fails and says why.

## Scope

- Linux on amd64, arm64, arm/v7, ppc64le, riscv64 and s390x, as a small binary. It is static, except on s390x,
  where it needs glibc.
- TLS uses [`rustls-graviola`](https://docs.rs/rustls-graviola) on `amd64` and `arm64`, so that no C crypto
  library is built there. Graviola needs AES and SHA-2 instructions on `arm64` (a Raspberry Pi 4 lacks
  them), and a CPU from about 2014 on `amd64`. Other architectures use
  [`aws-lc-rs`](https://docs.rs/aws-lc-rs), which needs a C compiler to build.
- Jobs run in containers through the Docker-compatible API (Podman, Docker) or on the host.
- Configuration comes from the environment. Create the runner in Forgejo and pass its UUID and token.
- No Gitea compatibility, no LXC, no `register` command and no `.runner` file.

## Installation

[The deployment guide](docs/deployment.md) shows how to run the runner with Docker or Podman, on a
machine or in Kubernetes. For Kubernetes there is a [Helm chart](chart/README.md):

```bash
helm install runner oci://ghcr.io/aellwein/forgejo-runner-rs/forgejo-runner-rs --version <version> \
  --set instanceUrl=https://forgejo.example.org --set existingSecret=<secret with uuid and token>
```

The binary comes with the container image below, or is built from crates.io, on Linux with Rust 1.101 or
later:

```bash
cargo install forgejo-runner --locked --version <version>
```

The crate also holds a library, which is the inside of the program and changes without notice.

## Container image

Each release publishes `ghcr.io/aellwein/forgejo-runner-rs` for amd64, arm64, arm/v7, ppc64le, riscv64 and
s390x. It holds the binary and CA certificates, without a shell or `node`: it runs jobs in containers, given the engine socket, as
user 65532. For `host` labels, copy the binary into an image of your own:

```dockerfile
COPY --from=ghcr.io/aellwein/forgejo-runner-rs:<version>@sha256:<digest> /bin/forgejo-runner /bin/
```

The runner needs no init in front of it. As the first process of a container it runs itself once more
as a child, waits for the processes that host jobs leave behind, and passes signals on.

## Releases

A release is made from `main`:

1. Set the version in `Cargo.toml` and `Cargo.lock`, and add `## <version> - <date>` to
   [CHANGELOG.md](CHANGELOG.md).
2. Once that is merged, push a signed tag of the same name, such as `git tag -s 1.0.0`.
3. The release workflow checks the tag, builds and signs the crate and the image, and waits for approval
   in the `crates-io` environment before it publishes to crates.io and the Helm chart.
4. Look at the draft of the GitHub release and publish it.

## Configuration

The runner is configured by environment variables. The only argument is `--version`, which prints the version
and the commit.

| Variable                          | Meaning                                                                       |
|-----------------------------------|-------------------------------------------------------------------------------|
| `FORGEJO_INSTANCE_URL`            | URL of the Forgejo instance                                                   |
| `FORGEJO_RUNNER_UUID`             | UUID of the runner                                                            |
| `FORGEJO_RUNNER_TOKEN`            | Token of the runner                                                           |
| `FORGEJO_RUNNER_TOKEN_FILE`       | File holding the token, instead of `FORGEJO_RUNNER_TOKEN`                     |
| `FORGEJO_RUNNER_LABELS`           | Comma-separated, such as `self-hosted:host,docker`                            |
| `FORGEJO_RUNNER_FETCH_INTERVAL`   | Seconds between asking for tasks, 2 by default                                |
| `FORGEJO_RUNNER_WORK_DIR`         | Directory for job workspaces, in the temporary directory by default           |
| `FORGEJO_RUNNER_TIMEOUT`          | Longest time a job may run, in seconds, 3 hours by default                    |
| `FORGEJO_RUNNER_CAPACITY`         | How many jobs run at once, 1 by default                                       |
| `FORGEJO_RUNNER_SHUTDOWN_TIMEOUT` | Seconds that running jobs may go on when the runner stops, 0 by default       |
| `FORGEJO_RUNNER_DOCKER_HOST`      | Address of the container engine, else `DOCKER_HOST` or `/var/run/docker.sock` |
| `FORGEJO_RUNNER_CACHE_DIR`        | Directory of the cache, `cache` in the work directory by default              |
| `FORGEJO_RUNNER_CACHE_SIZE`       | Most MiB that the cache takes, 10240 by default, 0 switches it off            |
| `FORGEJO_RUNNER_CACHE_HOST`       | Name or address under which jobs reach the runner, if it has to be said       |
| `FORGEJO_RUNNER_VALID_VOLUMES`    | What [containers may mount](#volumes-options-and-credentials), none by default |
| `FORGEJO_RUNNER_ENV_<NAME>`       | Gives every job the variable `<NAME>`, see [below](#variables-for-all-jobs)   |
| `DOCKER_CERT_PATH`                | Directory with `ca.pem`, `cert.pem` and `key.pem` for an engine on TCP        |
| `RUST_LOG`                        | Log filter, `info` by default                                                 |

A label is `name[:host]` or `name[:docker[://image]][?platform=os/arch]`. Without a scheme it runs in a
`node:26-trixie` container.

## Variables for all jobs

A variable `FORGEJO_RUNNER_ENV_<NAME>` of the runner is the variable `<NAME>` of every job, such as
`FORGEJO_RUNNER_ENV_HTTP_PROXY` for a proxy.

- The steps get it, on the host and in containers, including those of actions. Expressions find it in `env`.
  Service containers and the builds of images for actions do not.
- `env` of the workflow, the job and the step overrides it, and so does what steps write to `GITHUB_ENV`.
- The variables that the runner sets about the job override it too. Names that start with `GITHUB_` or
  `FORGEJO_` are refused.
- Its value is not masked in the log, and every workflow can read it. Give credentials to workflows as
  secrets instead.

## Stopping

On `SIGTERM` or `SIGINT` the runner fetches no more jobs. Those that run have
`FORGEJO_RUNNER_SHUTDOWN_TIMEOUT` seconds to end, and are then cancelled: steps with `if: always()` or
`cancelled()` and the post steps of actions still run, and Forgejo learns how the job ended.

Whatever stops the runner has to give it that long, and some time for the cleanup, or the job is left
behind. Kubernetes kills a pod after 30 seconds by default, see `terminationGracePeriodSeconds`, and
Docker a container after 10, see `--stop-timeout`. An engine that jobs use has to stay up meanwhile: in
Kubernetes, run it as a native sidecar, which stops after the runner.

## What a workflow can use

- **Steps** with `run`, and `uses` for [JavaScript actions](#actions).
- **Shells:** `bash`, `sh`, `pwsh`, `powershell`, `python` and `node`, run as GitHub runs them, or a command of
  your own with `{0}` for the script, such as `perl {0}`. Without a `shell` it is `bash`, or `sh` where there is
  none. The program has to be where the step runs. `cmd` is not supported, and `shell` takes no expression.
- **Expressions** in `run`, `env`, `working-directory`, `runs-on`, `if` and job `outputs`, with the
  contexts `github` (or `forgejo`), `env`, `secrets`, `vars`, `needs`, `inputs`, `steps`, `job` and
  `runner`.
- **Expressions for a setting:** `timeout-minutes` of a job or step, and the `env` of a job or step as a whole,
  such as `env: ${{ fromJSON(needs.setup.outputs.env) }}`. `continue-on-error` takes one in composite actions
  only: Forgejo refuses it in a workflow.
- **Functions:** `contains`, `startsWith`, `endsWith`, `format`, `join`, `toJSON`, `fromJSON`, `hashFiles`,
  `case`, `success`, `failure`, `always` and `cancelled`. As on GitHub, `case` gives the value it chose as it is,
  not as text like Forgejo Runner does, so that a `false` stays false.
- **Files:** `GITHUB_OUTPUT`, `GITHUB_ENV`, `GITHUB_PATH` and `GITHUB_STATE`, also under `FORGEJO_` names.
- **Commands:** `::add-mask::`, `::save-state::`, `::stop-commands::` and those that Forgejo shows itself, such as
  `::error::` and `::group::`. As in Forgejo Runner, `set-output`, `set-env` and `add-path` are ignored.

Secrets and tokens show as `***` in the log. This finds their exact text only: a secret that a step
encodes or cuts apart is not recognised.

## Actions

`uses: owner/repository[/path]@ref` names a tag, a branch or a full commit hash. It is fetched from the
default actions instance of Forgejo, or from the instance in `uses: https://host/owner/repository@ref`.
The runner fetches over HTTP itself and needs no `git` for that.

- The job needs `node` on its `PATH`: in its image, or on the host for a `host` label. The version that
  an action asks for (`node16`, `node20` and so on) is not checked.
- The token of the job is sent only to the instance of the job. For an instance served over `http` it is
  sent in clear text.
- `pre`, `main` and `post` run with `pre-if` and `post-if`.
- Actions are fetched anew for every job.
- With a `FORGEJO_RUNNER_CAPACITY` above 1, jobs run side by side. Those on the host share its user, home
  directory and ports.
- A job can name its own `container` with `image` and `env`. It then runs in it, also on a `host` label. It
  only reaches the cache if the runner has a `docker` label.
- `hashFiles` works in steps, with the hashes that GitHub computes. In a job in a container it needs
  `find` and `sha256sum` in the image. `--follow-symbolic-links` is not supported.
- What a step writes to `GITHUB_STEP_SUMMARY` is sent to Forgejo, which shows it if it can: at most 1 MiB
  per step.
- Artifacts are stored by Forgejo: every step gets the URLs and the token of the job in the `ACTIONS_*`
  variables. `actions/upload-artifact` and `download-artifact` from version 4 on refuse servers other
  than GitHub; use `https://code.forgejo.org/forgejo/upload-artifact@v4` and `download-artifact@v4`.
- [Docker actions](#docker-actions) need a container engine.

### Service containers

The `services` of a job run from before its first step until after its last one, in a network of their
own. This needs a [container engine](#container-engine).

- A job in a container finds a service by its name, such as `db:5432`.
- A job on the host reaches the ports that a service publishes, at `127.0.0.1` if the engine is on the same
  machine or pod. `job.services.<name>.ports['5432']` says which port it got.
- A service may set `image`, `env`, `ports`, `cmd` and `options`. An empty `image` stands for no service.
- `volumes`, `options` and `credentials` work as for [job containers](#volumes-options-and-credentials).
- The job starts once every service with a health check, of its own or of its image, passes it. The runner
  runs the check itself, as Podman without systemd does not. A service without one is not waited for.

### Docker actions

`uses: docker://image` runs a step in a container of that image, and so does an action whose
`runs.image` is `docker://image` or the path of a `Dockerfile`. This needs a
[container engine](#container-engine), also for jobs on the host.

- `with.entrypoint` and `with.args` replace what the image or the action sets.
- The container sees the directory of the job, with the workspace, at the same paths.
- For a job in a container it shares a volume and the network with the container of the job.
- For a job on the host the directory is bind-mounted, and the container uses the network of the machine
  of the engine. The engine must therefore see the work directory of the runner at the same path, as it
  does on the same machine, or in a sidecar that shares that directory.
- The `PATH` of the job, and what steps add to it, does not reach the container.
- Images of private registries need to be there already.
- A `Dockerfile` is built from the directory of the action, of at most 256 MiB, and what the build says is
  in the log of the step. The engine keeps the image as `forgejo-runner-rs-{runner}:a-{action}`, so that
  building it again is quick. The runner does not remove it.

### Local actions

`uses: ./path` names an action in the workspace, such as `./.forgejo/actions/build`. Check the repository
out first. The action is read when its step runs, so an earlier step can also create it.

- As on GitHub, its own `pre` does not run, but its `post` does.
- What the actions of a local composite action run before their steps runs right before it, not at the
  start of the job.

### Composite actions

Their `run` and `uses` steps run one after the other and are logged as one step of the job.

- They see their own `inputs` and `steps`, and no `secrets`. `success()` and `failure()` ask about the
  steps of the action alone.
- As in Forgejo Runner, their scripts also find the inputs in `INPUT_*` variables. Actions that they use
  get only their own.
- What they write to `GITHUB_ENV` and `GITHUB_PATH` stays for the rest of the job.
- Actions can use each other up to 10 deep.

## Cache

The runner serves the cache of `actions/cache` itself, over HTTP on a port that it picks. Keep its directory
on a volume, or the cache is gone with the container. Two runners must not share a directory.

- A job reads and writes the entries of its repository, through a URL of its own that ends with the job.
- A pull request also reads them, but what it writes is seen only by later runs of the same pull request.
- Entries are removed when unused for 7 days or 30 days old, and the least recently used ones when the
  cache is full.
- Jobs on the host reach the runner on `127.0.0.1`. Jobs in containers use the address of the runner's
  network interface. Set `FORGEJO_RUNNER_CACHE_HOST` if they cannot reach that; the runner then listens on
  all interfaces.
- This protects jobs in containers from each other. Jobs on the host run as the user of the runner and can
  change the files of the cache directly.

## Container engine

The runner does not bring an engine. It talks to Docker or Podman through their API, which you have to
provide: on a Unix socket (`unix:///path`, what `podman system service` serves) or over TCP
(`tcp://host:port`). containerd has no such API and is not supported.

Whoever can reach the API controls the engine, which usually means root on its machine.

- **Unix socket:** only who may open the file gets in. In Kubernetes, a sidecar with its socket on an
  `emptyDir` keeps the engine within the pod.
- **TCP with TLS:** set `DOCKER_CERT_PATH` to a directory with `ca.pem`, `cert.pem` and `key.pem`, as for
  the Docker CLI. Only TLS 1.3 is spoken. The runner checks the certificate of the engine against `ca.pem` and shows its own.
  The engine has to require it: `--tlsverify` for Docker, `--tls-client-ca` for Podman.
- **TCP without TLS** is accepted for `localhost` and loopback addresses only, with a warning, as anything
  on the machine can use it. For other hosts the runner does not start.

Do not give the runner the engine of the node.

## Jobs in containers

A `docker` label runs each job in a container of its own, which is removed afterwards. It needs a
[container engine](#container-engine).

- The image is pulled if the engine does not have it, which counts against the time limit of the job.
- The image needs `/bin/sh`. Steps use `bash` if it has it.
- Stopping a step, on cancellation or timeout, restarts the container: background processes of earlier
  steps end too, and files stay.
- The engine socket is not mounted into the job, so scripts cannot build or run containers.
- A job can name its own `container`, of which `image`, `env`, `volumes`, `options` and `credentials`
  are supported. Its `ports` are ignored.

### Volumes, options and credentials

The `container` of a job and its `services` may ask for more, as with Forgejo Runner. What is not allowed
is ignored, the job runs without it, and its log says so.

- `volumes`: a new volume, such as `/data`, goes with its container and is always allowed. A named volume
  (`cache:/cache`) or a directory of the engine's machine (`/srv/cache:/cache:ro`) needs a pattern in
  `FORGEJO_RUNNER_VALID_VOLUMES`, such as `cache,/srv/cache/*`. Patterns are separated by commas, `*`
  stands for any characters, also `/`, and `**` alone allows everything. None are allowed by default. A
  source with `..` is never allowed.
- `options`: `--volume` (under the same rule), `--tmpfs`, `--cpus`, `--memory`, `--hostname`, `--user`,
  `--group-add`, `--no-healthcheck` and the health check (`--health-cmd`, `--health-interval`,
  `--health-timeout`, `--health-retries`, `--health-start-period`). All others are ignored, such as
  `--privileged`, `--network`, `--cap-add` or `--device`.
- `credentials`: the `username` and `password` of the registry, such as `${{ secrets.REGISTRY_PASSWORD }}`.

Who can change a workflow can use all of this. Know what you allow:

- **Allowed directories give access to the engine's machine.** `**`, `/`, or the engine socket (also
  through a directory that holds it, such as `/var/run`) let a workflow take over that machine, and with
  it the runner. Symbolic links inside an allowed directory lead where they point.
- **Named volumes outlive jobs.** Any job that may mount one can read and change what others left there,
  such as a cache that a later release build trusts. This also holds across repositories that the runner
  serves.
- **Resources are not limited.** `--cpus` and `--memory` only lower what a container may use, if the
  workflow asks for it. `--tmpfs` takes memory of the machine.
- **`--user` and `--group-add`** choose who the processes run as. `0` is `root`, which, with an allowed
  directory, owns its files.
- **A pulled private image stays in the engine**, so that later jobs can use it without credentials.

## Host jobs are not isolated

A step on a `host` label runs as the user of the runner. It starts with a clean environment, so it does
not get the token from there, but it can read whatever that user can, including the token file and the
environment of the runner process. Run only workflows you trust, in a container of their own.

## Roadmap

- [x] Configuration from the environment, protocol client, declaring the runner
- [x] Fetching tasks, reporting state and logs
- [x] `run` steps on the host, cancellation and timeouts
- [x] Expressions, contexts, workflow commands and secret masking
- [x] Containers through the Docker-compatible API
- [x] JavaScript actions
- [x] Composite actions
- [x] Local actions and prebuilt Docker actions
- [x] Docker actions built from a `Dockerfile`
- [x] Artifacts
- [x] Cache
- [x] Matrix
- [x] Service containers
- [x] Step summaries
- [x] `hashFiles`
- [x] `container` of a job
- [x] `enable-openid-connect`
- [x] Reusable workflows that Forgejo expands, which needs a calling job without `runs-on`

Workflow syntax:

- [x] Shells other than `bash` and `sh`
- [x] Expressions in `continue-on-error`, `timeout-minutes` and as a whole `env`
- [x] The `case` function
- [x] `volumes`, `credentials`, `ports` and `options` of containers

Runner:

- [x] Several jobs at once
- [x] Variables for all jobs
- [x] A time limit for running jobs at shutdown
- [ ] Settings for containers: network, privileged, options, forced pulls
- [ ] Ephemeral runners and running a single job
- [ ] Several Forgejo connections
- [ ] An external cache server
- [ ] Instances with certificates that cannot be verified

Releases:

- [x] A signed Helm chart, published to an OCI registry
- [x] Publishing to crates.io, with approval

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo llvm-cov   # coverage, needs cargo-llvm-cov
```

The tests of actions need `git` and `node`. Those of TLS need `openssl`. Those that need a container engine run if
`FORGEJO_RUNNER_TEST_ENGINE` names its socket.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems as described in
[SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE). Parts from other projects are listed in [NOTICE](NOTICE).
