# Contributing

Thank you for your interest in forgejo-runner-rs. This page describes how to propose a change.

## Reporting bugs and requesting features

Open an issue on GitHub. Include the version or commit, your Forgejo version, the container engine and
the smallest workflow that shows the problem. Remove the runner token and job secrets before you post
anything.

For security problems, follow [SECURITY.md](SECURITY.md) instead.

## Scope

See the [README](README.md) and the [roadmap](docs/roadmap.md). Gitea compatibility, LXC, `register`
and the `.runner` file are out of scope.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo llvm-cov   # coverage, needs cargo-llvm-cov
```

The tests of actions need `git` and `node`. Those of TLS need `openssl`. Those that need a container engine run if
`FORGEJO_RUNNER_TEST_ENGINE` names its socket.

## Requirements for a change

- **Format and lint.** `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass.
- **Test.** `cargo test` passes, and a change of behavior comes with a test that fails without it.
  The tests of containers do nothing unless `FORGEJO_RUNNER_TEST_ENGINE` names the socket of Docker or
  Podman, as CI does.
- **No panics on input.** Data from the server, a workflow or a container ends in an error, not in
  `unwrap` or `expect`.
- **No unsafe code.** The crate forbids it.
- **Keep secrets out.** Do not log or commit tokens or job secrets. Tests use made-up values.
- **Pin versions.** Dependencies as `=major.minor.patch`, GitHub Actions by full commit SHA with the
  version as a comment, container images by digest.
- **Keep it small.** The runner is meant to be a small binary. Say why a new dependency is worth it,
  and prefer one written in Rust: no C sources and no C compiler, where a Rust alternative exists.
- **Keep the documentation true.** Update the README and [docs](docs) when configuration or behavior changes.
- **File header.** A new Rust file starts with the same three-line header as the others.
- **Credit ported code.** Code ported from Forgejo Runner keeps its license notice.

## Commits and pull requests

1. Create a branch from `main`. `main` takes changes only through pull requests.
2. Write commit messages as `scope: description`, for example `config: read the token from a file`.
3. Sign your commits.
4. Open a pull request that says what changed and why. One pull request holds one logical change.
   Pull requests are merged by squash or rebase.
5. All checks must pass before it is merged: `check` (format, clippy, tests and documentation),
   `coverage` and the static builds for amd64 and arm64.

## Releases

A release is made from `main`:

1. Set the version in `Cargo.toml` and `Cargo.lock`, and add `## <version> - <date>` to
   [CHANGELOG.md](CHANGELOG.md).
2. Once that is merged, push a signed tag of the same name, such as `git tag -s 1.0.0`.
3. The release workflow checks the tag, builds and signs the crate and the image, and waits for approval
   in the `crates-io` environment before it publishes to crates.io and the Helm chart.
4. Look at the draft of the GitHub release and publish it.

## Licensing

By contributing, you agree that your contribution is licensed under the
[GNU General Public License](LICENSE), version 3 or later.
