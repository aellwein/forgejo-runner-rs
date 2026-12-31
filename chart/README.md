# forgejo-runner-rs Helm chart

[![Artifact Hub](https://img.shields.io/endpoint?url=https://artifacthub.io/badge/repository/forgejo-runner-rs)](https://artifacthub.io/packages/helm/forgejo-runner-rs/forgejo-runner-rs)

Runs [forgejo-runner-rs](https://github.com/aellwein/forgejo-runner-rs), a Forgejo Actions runner written in Rust,
on Kubernetes 1.29 or later, with Docker or Podman next to it. The chart is published with every release.

## Installation

1. Create a runner in Forgejo, and note its UUID and token.
2. Put them into a secret, for example from two files:

   ```sh
   kubectl create secret generic my-runner -n forgejo-runner --from-file=uuid=./uuid --from-file=token=./token
   ```

3. Install the chart:

   ```sh
   helm install runner oci://ghcr.io/aellwein/forgejo-runner-rs/forgejo-runner-rs --version <version> \
     -n forgejo-runner --set instanceUrl=https://forgejo.example.org --set existingSecret=my-runner
   ```

## The engine

`engine.type` is `podman` (the default) or `docker`. It runs in the pod of the runner as a native sidecar, so it
starts before the runner and stops after it, and its socket stays within the pod.

The Podman image has no `arm/v7` and `riscv64`: set `engine.type=docker` there.

**The engine is privileged: treat the pod as root on its node.** Use it only for workflows you trust, and do not
put it next to workloads that must be protected from it.

## Jobs

The default label `docker` runs each job in a container of `node:26-trixie`. Change it with `labels`, and name
images in full, such as `docker.io/library/debian:trixie`, as Podman needs it.

The image of the runner has no shell, so `host` labels need an image of your own, with the runner at
`/bin/forgejo-runner` and what your jobs need. Set it with `image.repository`, `image.tag` and an empty `image.hash`.

Every job gets the variable `<NAME>` of a `FORGEJO_RUNNER_ENV_<NAME>` of the runner:

```yaml
extraEnv:
  - name: FORGEJO_RUNNER_ENV_HTTP_PROXY
    value: http://proxy.example.org:3128
```

## Values

| Key                                      | Default          | Purpose                                                |
| ---------------------------------------- | ---------------- | ------------------------------------------------------ |
| `instanceUrl`                            | none, required   | URL of the Forgejo instance                            |
| `existingSecret`                         | none, required   | Secret with the UUID and token of the runner           |
| `secretKeys.uuid`, `secretKeys.token`    | `uuid`, `token`  | Keys of that secret                                    |
| `labels`                                 | `docker` label   | What the runner takes jobs for                         |
| `capacity`                               | `1`              | Jobs that run at once                                  |
| `shutdownTimeoutSeconds`                 | `600`            | Time of running jobs when the pod stops                |
| `cleanupSeconds`                         | `300`            | Time of cancelled jobs to clean up                     |
| `image.*`                                | release digest   | Image of the runner                                    |
| `resources`                              | none             | Requests and limits of the runner                      |
| `engine.type`                            | `podman`         | `podman` or `docker`                                   |
| `engine.podman.image`, `.docker.image`   | pinned by digest | Image of the engine                                    |
| `engine.resources`                       | none             | Requests and limits of the engine, where jobs run      |
| `engine.storage.sizeLimit`               | `20Gi`           | Space for images, gone with the pod                    |
| `engine.storage.existingClaim`           | none             | Claim that keeps the images                            |
| `engine.prune.*`                         | on, `48h`, `6h`  | Removes unused images                                  |
| `work.sizeLimit`                         | `10Gi`           | Work directory of the jobs                             |
| `cache.sizeMiB`                          | `4096`           | Size of the cache of `actions/cache`, 0 for none       |
| `cache.persistence.*`                    | off              | Keeps the cache on a volume                            |
| `extraEnv`, `extraVolumes`,              | none             | For what the chart does not set, see [configuration]   |
| `extraVolumeMounts`                      |                  | of the runner                                          |

[configuration]: https://github.com/aellwein/forgejo-runner-rs/blob/main/docs/configuration.md

All values, with `nodeSelector`, `tolerations`, `affinity` and the rest, are in [values.yaml](values.yaml).

## Verification

The chart is signed. Check it with `helm pull --verify`, using the key named in `Chart.yaml`. The GitHub release
holds the same chart with a GPG signature, a Sigstore bundle and provenance.
