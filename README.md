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
the [roadmap](docs/roadmap.md). A job that needs them fails and says why.

## Scope

- Linux on amd64, arm64, arm/v7, ppc64le, riscv64 and s390x, as a small binary. It is static, except on riscv64 and
  s390x, where it needs glibc.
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

## Configuration

The runner is configured by environment variables. These are needed, the [others](docs/configuration.md)
have defaults:

| Variable                 | Meaning                                              |
|--------------------------|------------------------------------------------------|
| `FORGEJO_INSTANCE_URL`   | URL of the Forgejo instance                          |
| `FORGEJO_RUNNER_UUID`    | UUID of the runner                                   |
| `FORGEJO_RUNNER_TOKEN`   | Token of the runner, or `FORGEJO_RUNNER_TOKEN_FILE`  |
| `FORGEJO_RUNNER_LABELS`  | Comma-separated, such as `self-hosted:host,docker`   |

## Documentation

| Page                                   | About                                                          |
|----------------------------------------|----------------------------------------------------------------|
| [Deployment](docs/deployment.md)       | The container image, and running it with Docker or Kubernetes  |
| [Configuration](docs/configuration.md) | Variables and labels of the runner, stopping and the cache     |
| [Workflows](docs/workflows.md)         | Supported syntax, expressions and actions                      |
| [Containers](docs/containers.md)       | The engine, job and service containers, and what they may risk |
| [Roadmap](docs/roadmap.md)             | What is done and what is missing                               |

Jobs on a `host` label are [not isolated](docs/containers.md#host-jobs-are-not-isolated) from the runner.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) on how to build, test and release. Report security problems as
described in [SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE). Parts from other projects are listed in [NOTICE](NOTICE).
