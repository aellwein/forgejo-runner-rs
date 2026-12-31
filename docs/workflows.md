# Workflows

What the workflows that the runner runs can use. What is not supported yet is in the
[roadmap](roadmap.md).

## Syntax

- **Steps** with `run`, and `uses` for [JavaScript actions](#actions).
- **Shells:** `bash`, `sh`, `pwsh`, `powershell`, `python` and `node`, run as GitHub runs them, or a command of
  your own with `{0}` for the script, such as `perl {0}`. Without a `shell` it is `bash`, or `sh` where there is
  none. The program has to be where the step runs. `cmd` is not supported, and `shell` takes no expression.
- **Expressions** in `run`, `env`, `working-directory`, `runs-on`, `if` and job `outputs`, with the
  contexts `github` (or `forgejo`), `env`, `secrets`, `vars`, `needs`, `inputs`, `steps`, `job` and
  `runner`.
- **Expressions for a setting:** `timeout-minutes` of a job or step, and the `env` of a job or step as a whole,
  such as `env: ${{ fromJSON(needs.setup.outputs.env) }}`. `continue-on-error` takes one in composite actions
  only: Forgejo refuses it in a workflow.
- **Functions:** `contains`, `startsWith`, `endsWith`, `format`, `join`, `toJSON`, `fromJSON`, `hashFiles`,
  `case`, `success`, `failure`, `always` and `cancelled`. As on GitHub, `case` gives the value it chose as it is,
  not as text like Forgejo Runner does, so that a `false` stays false.
- **Files:** `GITHUB_OUTPUT`, `GITHUB_ENV`, `GITHUB_PATH` and `GITHUB_STATE`, also under `FORGEJO_` names.
- **Commands:** `::add-mask::`, `::save-state::`, `::stop-commands::` and those that Forgejo shows itself, such as
  `::error::` and `::group::`. As in Forgejo Runner, `set-output`, `set-env` and `add-path` are ignored.
- `hashFiles` works in steps, with the hashes that GitHub computes. In a job in a container it needs
  `find` and `sha256sum` in the image. `--follow-symbolic-links` is not supported.
- What a step writes to `GITHUB_STEP_SUMMARY` is sent to Forgejo, which shows it if it can: at most 1 MiB
  per step.

Secrets and tokens show as `***` in the log. This finds their exact text only: a secret that a step
encodes or cuts apart is not recognised.

## Actions

`uses: owner/repository[/path]@ref` names a tag, a branch or a full commit hash. It is fetched from the
default actions instance of Forgejo, or from the instance in `uses: https://host/owner/repository@ref`.
The runner fetches over HTTP itself and needs no `git` for that.

- The job needs `node` on its `PATH`: in its image, or on the host for a `host` label. The version that
  an action asks for (`node16`, `node20` and so on) is not checked.
- The token of the job is sent only to the instance of the job. For an instance served over `http` it is
  sent in clear text.
- `pre`, `main` and `post` run with `pre-if` and `post-if`.
- Actions are fetched anew for every job.
- Artifacts are stored by Forgejo: every step gets the URLs and the token of the job in the `ACTIONS_*`
  variables. `actions/upload-artifact` and `download-artifact` from version 4 on refuse servers other
  than GitHub; use `https://code.forgejo.org/forgejo/upload-artifact@v4` and `download-artifact@v4`.
- [Docker actions](#docker-actions) need a container engine.

### Docker actions

`uses: docker://image` runs a step in a container of that image, and so does an action whose
`runs.image` is `docker://image` or the path of a `Dockerfile`. This needs a
[container engine](containers.md#container-engine), also for jobs on the host.

- `with.entrypoint` and `with.args` replace what the image or the action sets.
- The container sees the directory of the job, with the workspace, at the same paths.
- For a job in a container it shares a volume and the network with the container of the job.
- For a job on the host the directory is bind-mounted, and the container uses the network of the machine
  of the engine. The engine must therefore see the work directory of the runner at the same path, as it
  does on the same machine, or in a sidecar that shares that directory.
- The `PATH` of the job, and what steps add to it, does not reach the container.
- Images of private registries need to be there already.
- A `Dockerfile` is built from the directory of the action, of at most 256 MiB, and what the build says is
  in the log of the step. The engine keeps the image as `forgejo-runner-rs-{runner}:a-{action}`, so that
  building it again is quick. The runner does not remove it.

### Local actions

`uses: ./path` names an action in the workspace, such as `./.forgejo/actions/build`. Check the repository
out first. The action is read when its step runs, so an earlier step can also create it.

- As on GitHub, its own `pre` does not run, but its `post` does.
- What the actions of a local composite action run before their steps runs right before it, not at the
  start of the job.

### Composite actions

Their `run` and `uses` steps run one after the other and are logged as one step of the job.

- They see their own `inputs` and `steps`, and no `secrets`. `success()` and `failure()` ask about the
  steps of the action alone.
- As in Forgejo Runner, their scripts also find the inputs in `INPUT_*` variables. Actions that they use
  get only their own.
- What they write to `GITHUB_ENV` and `GITHUB_PATH` stays for the rest of the job.
- Actions can use each other up to 10 deep.
