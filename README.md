# forgejo-runner-rs

[![CI](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/aellwein/forgejo-runner-rs/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/aellwein/forgejo-runner-rs/graph/badge.svg?token=2BTkJYWTFO)](https://codecov.io/gh/aellwein/forgejo-runner-rs)

A [Forgejo Actions](https://forgejo.org/docs/latest/user/actions/) runner written in Rust, rewritten
from [Forgejo Runner](https://code.forgejo.org/forgejo/runner).

**Status:** it fetches jobs and reports them, but cannot run their steps yet, so every job fails.

## Scope

- Linux on arm64 and amd64, as a small static binary.
- TLS uses [`rustls-graviola`](https://docs.rs/rustls-graviola), so no C crypto library is built. It
  needs AES and SHA-2 instructions on arm64 (a Raspberry Pi 4 lacks them), and a CPU from about 2014
  on amd64.
- Jobs run in containers through the Docker-compatible API (Podman, Docker) or on the host.
- Configuration comes from the environment. Create the runner in Forgejo and pass its UUID and token.
- No Gitea compatibility, no LXC, no `register` command and no `.runner` file.

## Configuration

| Variable                        | Meaning                                                   |
|---------------------------------|-----------------------------------------------------------|
| `FORGEJO_INSTANCE_URL`          | URL of the Forgejo instance                               |
| `FORGEJO_RUNNER_UUID`           | UUID of the runner                                        |
| `FORGEJO_RUNNER_TOKEN`          | Token of the runner                                       |
| `FORGEJO_RUNNER_TOKEN_FILE`     | File holding the token, instead of `FORGEJO_RUNNER_TOKEN` |
| `FORGEJO_RUNNER_LABELS`         | Comma-separated, such as `self-hosted:host,docker`        |
| `FORGEJO_RUNNER_FETCH_INTERVAL` | Seconds between asking for tasks, 2 by default            |
| `RUST_LOG`                      | Log filter, `info` by default                             |

A label is `name[:host]` or `name[:docker[://image]][?platform=os/arch]`. Without a scheme it runs in a
`node:22-bookworm` container.

## Roadmap

- [x] Configuration from the environment, protocol client, declaring the runner
- [x] Fetching tasks, reporting state and logs
- [ ] `run` steps on the host, cancellation and timeouts
- [ ] Expressions, contexts, workflow commands and secret masking
- [ ] Containers through the Docker-compatible API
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
