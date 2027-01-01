# Changelog

This file lists what changes between releases. The versions follow [SemVer](https://semver.org/) for the
runner: its configuration, and what it does with a workflow. The library in the crate is not covered.

## 1.3.1 - 2027-01-01

### Fixed

- The chart of 1.3.0 names a Podman image that quay.io no longer has, so a pod with `engine.type: podman` cannot
  start where the image is not there already. The chart now names the images of both engines, Podman and
  Docker, by their tags only, without a digest. To pin a build, set `engine.<engine>.image.tag` to
  `<tag>@sha256:<digest>`.

## 1.3.0 - 2026-12-31

### Added

- `volumes`, `options` and `credentials` of job containers and services, and `ports` of job containers,
  which are ignored. What may be mounted is set with `FORGEJO_RUNNER_VALID_VOLUMES`.
- The shells `pwsh`, `powershell`, `python` and `node`, and commands of your own with `{0}` for the script.
- `FORGEJO_RUNNER_ENV_<NAME>` gives every job the variable `<NAME>`.
- The `case` function in expressions. It keeps the type of the value it chooses, as GitHub does; Forgejo Runner
  turns it into text.
- Expressions in `timeout-minutes`, and for the `env` of a job or step as a whole.
- Expressions in `continue-on-error` of the steps of composite actions. Forgejo refuses them in a workflow.

### Fixed

- The `riscv64` binary uses glibc instead of musl, and its image holds the C library. The musl that Rust ships
  does not align the stack of a new thread to 16 bytes on `riscv64`, which can crash the cryptography of TLS,
  depending on how the binary happens to be laid out.

## 1.2.0 - 2026-12-30

### Added

- Images for `linux/arm/v7`, `linux/ppc64le`, `linux/riscv64` and `linux/s390x`. They are cross-compiled, and
  tested in emulation only. The binary for `s390x` needs glibc.

### Changed

- `runner.arch` and `RUNNER_ARCH` are `ARM` on 32-bit ARM, and `undefined` on other architectures than x86 and
  ARM, as with the Go runner.

## 1.1.0 - 2026-12-30

### Added

- The first line of the log names the version and the commit of the runner, and `--version` prints them.

### Changed

- An argument other than `--version` is an error. Before, it was ignored and the runner started.

## 1.0.0 - 2026-12-30

The first stable release, and the first on crates.io besides its release candidates.

### Added

- `FORGEJO_RUNNER_SHUTDOWN_TIMEOUT` says how long running jobs may go on when the runner stops.
- The progress of image pulls is in the log of the job.
- A guide to deployment, in `docs/deployment.md`.
- The crate `forgejo-runner` on crates.io, with signatures and provenance on the GitHub release.
- A signed Helm chart on ghcr.io, with Docker or Podman next to the runner.

### Changed

- On `SIGTERM` or `SIGINT` running jobs are cancelled, unless a time is set for them. Before, the runner
  waited for them without limit.

### Fixed

- A job or step with `timeout-minutes` failed at once, as Forgejo sends the number as a string.
- The output of a step shows in Forgejo while it runs, not only once it has ended.
- No output is held back or dropped: chatty steps and `Dockerfile` builds keep up, a carriage return ends
  a line, and a stream from the container engine that breaks off is said to have.

The changes are those since 0.4.0.

## 1.0.0-rc.3 - 2026-12-30

### Added

- A signed Helm chart on ghcr.io, with Docker or Podman next to the runner.

## 1.0.0-rc.2 - 2026-12-30

### Fixed

- A job or step with `timeout-minutes` failed at once, as Forgejo sends the number as a string.

## 1.0.0-rc.1 - 2026-12-29

The first release candidate for 1.0.0, and the first release on crates.io.

### Added

- `FORGEJO_RUNNER_SHUTDOWN_TIMEOUT` says how long running jobs may go on when the runner stops.
- The progress of image pulls is in the log of the job.
- A guide to deployment, in `docs/deployment.md`.
- The crate `forgejo-runner` on crates.io, with signatures and provenance on the GitHub release.

### Changed

- On `SIGTERM` or `SIGINT` running jobs are cancelled, unless a time is set for them. Before, the runner
  waited for them without limit.

### Fixed

- The output of a step shows in Forgejo while it runs, not only once it has ended.
- No output is held back or dropped: chatty steps and `Dockerfile` builds keep up, a carriage return ends
  a line, and a stream from the container engine that breaks off is said to have.

## Before 1.0.0

The releases 0.1.0 to 0.4.0 published a container image only.
