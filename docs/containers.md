# Containers

Jobs, services and Docker actions run in containers of an engine that you provide.

## Container engine

The runner does not bring an engine. It talks to Docker or Podman through their API, which you have to
provide: on a Unix socket (`unix:///path`, what `podman system service` serves) or over TCP
(`tcp://host:port`). containerd has no such API and is not supported.

Whoever can reach the API controls the engine, which usually means root on its machine.

- **Unix socket:** only who may open the file gets in. In Kubernetes, a sidecar with its socket on an
  `emptyDir` keeps the engine within the pod.
- **TCP with TLS:** set `DOCKER_CERT_PATH` to a directory with `ca.pem`, `cert.pem` and `key.pem`, as for
  the Docker CLI. Only TLS 1.3 is spoken. The runner
  checks the certificate of the engine against `ca.pem` and shows its own.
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
  are supported. Its `ports` are ignored. It then runs in it, also on a `host` label. It only reaches the
  cache if the runner has a `docker` label.

## Service containers

The `services` of a job run from before its first step until after its last one, in a network of their
own. This needs a [container engine](#container-engine).

- A job in a container finds a service by its name, such as `db:5432`.
- A job on the host reaches the ports that a service publishes, at `127.0.0.1` if the engine is on the same
  machine or pod. `job.services.<name>.ports['5432']` says which port it got.
- A service may set `image`, `env`, `ports`, `cmd` and `options`. An empty `image` stands for no service.
- `volumes`, `options` and `credentials` work as for [job containers](#volumes-options-and-credentials).
- The job starts once every service with a health check, of its own or of its image, passes it. The runner
  runs the check itself, as Podman without systemd does not. A service without one is not waited for.

## Volumes, options and credentials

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
