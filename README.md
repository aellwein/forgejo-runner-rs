# forgejo-runner-rs

[![CI](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/aellwein/forgejo-runner-rs/graph/badge.svg?token=2BTkJYWTFO)](https://codecov.io/gh/aellwein/forgejo-runner-rs)

A [Forgejo Actions](https://forgejo.org/docs/latest/user/actions/) runner written in Rust, rewritten
from [Forgejo Runner](https://code.forgejo.org/forgejo/runner).

**Status:** it runs `run` steps on the host or in a container, with `if`, expressions and secrets. A job
that needs anything else, such as `uses:` or a matrix, fails and says why.

## Scope

- Linux on arm64 and amd64, as a small static binary.
- TLS uses [`rustls-graviola`](https://docs.rs/rustls-graviola), so no C crypto library is built. It
  needs AES and SHA-2 instructions on arm64 (a Raspberry Pi 4 lacks them), and a CPU from about 2014
  on amd64.
- Jobs run in containers through the Docker-compatible API (Podman, Docker) or on the host.
- Configuration comes from the environment. Create the runner in Forgejo and pass its UUID and token.
- No Gitea compatibility, no LXC, no `register` command and no `.runner` file.

## Configuration

| Variable                        | Meaning                                                                      |
|---------------------------------|------------------------------------------------------------------------------|
| `FORGEJO_INSTANCE_URL`          | URL of the Forgejo instance                                                  |
| `FORGEJO_RUNNER_UUID`           | UUID of the runner                                                           |
| `FORGEJO_RUNNER_TOKEN`          | Token of the runner                                                          |
| `FORGEJO_RUNNER_TOKEN_FILE`     | File holding the token, instead of `FORGEJO_RUNNER_TOKEN`                    |
| `FORGEJO_RUNNER_LABELS`         | Comma-separated, such as `self-hosted:host,docker`                           |
| `FORGEJO_RUNNER_FETCH_INTERVAL` | Seconds between asking for tasks, 2 by default                               |
| `FORGEJO_RUNNER_WORK_DIR`       | Directory for job workspaces, in the temporary directory by default          |
| `FORGEJO_RUNNER_TIMEOUT`        | Longest time a job may run, in seconds, 3 hours by default                   |
| `FORGEJO_RUNNER_DOCKER_HOST`    | Socket of the container engine, else `DOCKER_HOST` or `/var/run/docker.sock` |
| `RUST_LOG`                      | Log filter, `info` by default                                                |

A label is `name[:host]` or `name[:docker[://image]][?platform=os/arch]`. Without a scheme it runs in a
`node:26-trixie` container.

## What a workflow can use

- **Expressions** in `run`, `env`, `working-directory`, `runs-on`, `if` and job `outputs`, with the
  contexts `github` (or `forgejo`), `env`, `secrets`, `vars`, `needs`, `inputs`, `steps`, `job` and
  `runner`.
- **Functions:** `contains`, `startsWith`, `endsWith`, `format`, `join`, `toJSON`, `fromJSON`, `success`,
  `failure`, `always` and `cancelled`. `hashFiles` is not there yet.
- **Files:** `GITHUB_OUTPUT`, `GITHUB_ENV` and `GITHUB_PATH`, also under `FORGEJO_` names.
- **Commands:** `::add-mask::`, `::stop-commands::` and those that Forgejo shows itself, such as
  `::error::` and `::group::`. As in Forgejo Runner, `set-output`, `set-env` and `add-path` are ignored.

Secrets and tokens show as `***` in the log. This finds their exact text only: a secret that a step
encodes or cuts apart is not recognised.

## Jobs in containers

A `docker` label runs each job in a container of its own, which is removed afterwards. It needs Docker or
Podman on a Unix socket; for Podman that is what `podman system service` serves. containerd has no such
API and is not supported.

- The image is pulled if the engine does not have it, which counts against the time limit of the job.
  Private registries need the image to be there already, as the runner cannot log in to them yet.
- The image needs `/bin/sh`. Steps use `bash` if it has it.
- Stopping a step, on cancellation or timeout, restarts the container: background processes of earlier
  steps end too, and files stay.
- The engine socket is not mounted into the job, so jobs cannot build or run containers.
- `container:` and `services:` in a workflow are not supported yet.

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
- [ ] JavaScript, composite and Docker actions
- [ ] Cache and artifact support
- [ ] Matrix, service containers and reusable workflows
- [ ] The rest of the workflow syntax

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo llvm-cov   # coverage, needs cargo-llvm-cov
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems as described in
[SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE). Parts from other projects are listed in [NOTICE](NOTICE).
