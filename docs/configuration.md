# Configuration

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
| `FORGEJO_RUNNER_VALID_VOLUMES`    | What [containers may mount][volumes], none by default                         |
| `FORGEJO_RUNNER_ENV_<NAME>`       | Gives every job the variable `<NAME>`, see [below][variables]                 |
| `DOCKER_CERT_PATH`                | Directory with `ca.pem`, `cert.pem` and `key.pem` for an engine on TCP        |
| `RUST_LOG`                        | Log filter, `info` by default                                                 |

[volumes]: containers.md#volumes-options-and-credentials
[variables]: #variables-for-all-jobs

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

## Several jobs at once

With a `FORGEJO_RUNNER_CAPACITY` above 1, jobs run side by side. Those on the host share its user, home
directory and ports.

## Stopping

On `SIGTERM` or `SIGINT` the runner fetches no more jobs. Those that run have
`FORGEJO_RUNNER_SHUTDOWN_TIMEOUT` seconds to end, and are then cancelled: steps with `if: always()` or
`cancelled()` and the post steps of actions still run, and Forgejo learns how the job ended.

Whatever stops the runner has to give it that long, and some time for the cleanup, or the job is left
behind. Kubernetes kills a pod after 30 seconds by default, see `terminationGracePeriodSeconds`, and
Docker a container after 10, see `--stop-timeout`. An engine that jobs use has to stay up meanwhile: in
Kubernetes, run it as a native sidecar, which stops after the runner.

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
