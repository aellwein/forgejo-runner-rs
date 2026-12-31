# Roadmap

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
