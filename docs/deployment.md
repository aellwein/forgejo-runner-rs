# Deployment

The runner needs the URL of your Forgejo instance, the UUID and token of a runner that you have created
there, and labels. For jobs in containers it needs Docker or Podman, which it does not bring. All settings
are in [Configuration](configuration.md).

Whoever can reach the socket of the engine usually has root on its machine. Do not give the runner an
engine that runs things you do not want a job to touch.

## Labels

| Label                            | Jobs run                                                  | Needs                 |
|----------------------------------|-----------------------------------------------------------|-----------------------|
| `docker:docker://node:26-trixie` | in a container of their own                               | a container engine    |
| `self-hosted:host`               | next to the runner, with its user and what is installed  | `bash`, `node`, tools |

[Host jobs are not isolated](containers.md#host-jobs-are-not-isolated).

## Container image

Each release publishes `ghcr.io/aellwein/forgejo-runner-rs` for amd64, arm64, arm/v7, ppc64le, riscv64 and
s390x. It holds the binary and CA certificates, without a shell or `node`: it runs jobs in containers, given the engine socket, as
user 65532. For `host` labels, copy the binary into an image of your own:

```dockerfile
COPY --from=ghcr.io/aellwein/forgejo-runner-rs:<version>@sha256:<digest> /bin/forgejo-runner /bin/
```

The runner needs no init in front of it. As the first process of a container it runs itself once more
as a child, waits for the processes that host jobs leave behind, and passes signals on.

## With Docker

The published image runs jobs in containers. It has no shell, so it cannot run host jobs. It runs as user
65532, which needs the group of the socket, and has to be able to read the token file.

```bash
docker run --detach --name forgejo-runner --restart unless-stopped --stop-timeout 30 \
  --group-add "$(stat -c %g /var/run/docker.sock)" \
  --volume /var/run/docker.sock:/var/run/docker.sock \
  --volume /etc/forgejo-runner/token:/run/secrets/token:ro \
  --env FORGEJO_INSTANCE_URL=https://forgejo.example.org \
  --env FORGEJO_RUNNER_UUID=<uuid> \
  --env FORGEJO_RUNNER_TOKEN_FILE=/run/secrets/token \
  --env FORGEJO_RUNNER_LABELS=docker:docker://node:26-trixie \
  ghcr.io/aellwein/forgejo-runner-rs:<version>
```

The cache of `actions/cache` is in the container and goes with it. To keep it, mount a directory that user
65532 owns, and name it in `FORGEJO_RUNNER_CACHE_DIR`.

## On a machine, with Docker or Podman

Install the binary and run it under systemd, as a user of its own. With Podman, that user runs its own
engine, without root:

```bash
loginctl enable-linger forgejo-runner
systemctl --user --machine=forgejo-runner@ enable --now podman.socket
```

```ini
# /etc/systemd/system/forgejo-runner.service
[Unit]
Description=Forgejo Actions runner
After=network-online.target
Wants=network-online.target

[Service]
User=forgejo-runner
StateDirectory=forgejo-runner
Environment=FORGEJO_INSTANCE_URL=https://forgejo.example.org
Environment=FORGEJO_RUNNER_UUID=<uuid>
Environment=FORGEJO_RUNNER_TOKEN_FILE=/etc/forgejo-runner/token
Environment=FORGEJO_RUNNER_LABELS=docker:docker://node:26-trixie
Environment=FORGEJO_RUNNER_WORK_DIR=/var/lib/forgejo-runner
Environment=FORGEJO_RUNNER_DOCKER_HOST=unix:///run/user/<uid of forgejo-runner>/podman/podman.sock
Environment=FORGEJO_RUNNER_SHUTDOWN_TIMEOUT=600
ExecStart=/usr/local/bin/forgejo-runner
Restart=always
# Only the runner gets the signal to stop, so that it can end its jobs itself.
KillMode=mixed
TimeoutStopSec=960

[Install]
WantedBy=multi-user.target
```

For Docker, replace `FORGEJO_RUNNER_DOCKER_HOST` with `SupplementaryGroups=docker`.

## In Kubernetes

The [Helm chart](../chart/README.md) sets all of this up. Without Helm:

Run the engine as a sidecar in the pod of the runner, so that its socket stays within the pod. As a native
sidecar (an init container with `restartPolicy: Always`) it starts before the runner and stops after it.
Docker actions in host jobs mount the workspace, so both containers have the work directory at the same
path.

The engine needs a privileged container. Treat the pod as root on its node.

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: forgejo-runner
spec:
  selector:
    matchLabels:
      app: forgejo-runner
  # Two pods would share one registration.
  strategy:
    type: Recreate
  template:
    metadata:
      labels:
        app: forgejo-runner
    spec:
      automountServiceAccountToken: false
      # The shutdown timeout, and time for the cleanup after it.
      terminationGracePeriodSeconds: 960
      initContainers:
        - name: engine
          image: quay.io/podman/stable:<version>
          restartPolicy: Always
          command: ["/bin/sh", "-c"]
          args:
            - |
              rm -f /run/engine/podman.sock
              exec podman system service --time=0 unix:///run/engine/podman.sock
          startupProbe:
            exec:
              command: ["test", "-S", "/run/engine/podman.sock"]
            periodSeconds: 1
            failureThreshold: 60
          securityContext:
            privileged: true
          volumeMounts:
            - { name: engine, mountPath: /run/engine }
            - { name: work, mountPath: /var/lib/forgejo-runner }
            - { name: storage, mountPath: /var/lib/containers }
      containers:
        - name: runner
          image: ghcr.io/aellwein/forgejo-runner-rs:<version>
          env:
            - { name: FORGEJO_INSTANCE_URL, value: "https://forgejo.example.org" }
            - name: FORGEJO_RUNNER_UUID
              valueFrom: { secretKeyRef: { name: forgejo-runner, key: uuid } }
            - { name: FORGEJO_RUNNER_TOKEN_FILE, value: /run/secrets/forgejo-runner/token }
            - { name: FORGEJO_RUNNER_LABELS, value: "docker:docker://node:26-trixie" }
            - { name: FORGEJO_RUNNER_DOCKER_HOST, value: "unix:///run/engine/podman.sock" }
            - { name: FORGEJO_RUNNER_WORK_DIR, value: /var/lib/forgejo-runner }
            - { name: FORGEJO_RUNNER_SHUTDOWN_TIMEOUT, value: "600" }
          # The socket of the engine belongs to root.
          securityContext:
            runAsUser: 0
          volumeMounts:
            - { name: engine, mountPath: /run/engine }
            - { name: work, mountPath: /var/lib/forgejo-runner }
            - { name: token, mountPath: /run/secrets/forgejo-runner, readOnly: true }
      volumes:
        - name: engine
          emptyDir: {}
        - name: work
          emptyDir: {}
        - name: storage
          emptyDir:
            sizeLimit: 20Gi
        - name: token
          secret:
            secretName: forgejo-runner
            items:
              - { key: token, path: token }
```

Pin the images by digest. For host jobs, build an image of your own with the runner and the tools of your
jobs, see [Container image](#container-image).

## Keep the disk from filling up

The runner removes its containers, but not the images that it has pulled or built, nor what your scripts
leave behind. Remove old ones regularly, for example with a timer or a second sidecar:

```bash
podman image prune --all --force --filter until=48h
```

## When something is wrong

- **The job stays pending:** the runner has no label that the job asks for, or it was created for another
  repository or organisation than that of the job.
- **"the container engine is not there":** the runner cannot reach the socket. Check its path and who may
  open it.
- **Jobs cannot reach the cache:** set `FORGEJO_RUNNER_CACHE_HOST` to an address of the runner that job
  containers can reach.
