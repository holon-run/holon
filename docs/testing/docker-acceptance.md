# Docker Release Acceptance

This plan defines release-level acceptance testing for the real Holon process.
It complements Rust module and integration tests; it does not replace them.

## Goal

Verify that the built and published Holon artifact works across the process,
HTTP, persistence, workspace, worktree, restart, and upgrade boundaries that
unit tests cannot fully represent.

The primary test subject is:

```text
Docker container -> holon serve -> public CLI/HTTP contracts
```

Tests must not construct `RuntimeHost` directly.

For credential-free network fault injection and bounded fallback evidence, see
[Isolated fallback-storm acceptance](fallback-storm-acceptance.md). That opt-in
suite is separate from the real-provider release gate below.

## Environment model

- Run `holon serve` in the foreground as the container's main process.
- Give every scenario an isolated Docker network, `HOLON_HOME`, workspace
  parent directory, and randomly generated control token.
- Do not expose a fixed host port. Use an internal Docker network or a random
  published port.
- Mount the parent of a temporary Git repository so Holon can create sibling
  managed worktrees.
- Use a deterministic scripted provider for default acceptance tests. Keep
  real-provider checks in a separate opt-in live suite.
- Preserve container logs, a bounded runtime-data summary, and workspace or
  worktree metadata when a scenario fails.
- For upgrade tests, start an old release image and the candidate image
  against the same persistent volume in sequence.

The base image contains Holon plus basic shell, Git, SSH, CA, archive, and HTTP
utilities. Project-specific acceptance fixtures may derive from it to install
additional language toolchains.

## Required deterministic daemon lifecycle gate

`runtime-lifecycle-required` uses a scripted provider and the real candidate
daemon, not a process-local runtime fixture. Pull-request CI and Release E2E run
all three cases with strict tool assertions:

- `runtime-agent-lifecycle`: public creation, restart, operator deletion and
  durable tombstone.
- `runtime-shared-credential-delete`: actual supervised child creation and
  tool deletion under a shared credential profile, deletion convergence,
  same-ID recreation and stale-incarnation rejection, with the parent and a
  retained sibling still able to complete Results after restart.
- `runtime-upgrade-v030`: five previous-release turns, unchanged migration and
  backfill assertions, at least three public conversation pages with no missing
  or duplicated old turn/input/Result identities, then a cold restart and old
  Result reads **before** a new candidate prompt completes a durable Result.

```bash
python3 scripts/prepare-previous-release-image.py --ref v0.30.0 \
  --expected-sha256 20d5b7c544c9d55977188e69e03fc90825748c5d26dd47e9d5b32c9146c4e32c
python3 scripts/docker-e2e.py --image holon:candidate --skip-build \
  --previous-image holon-e2e-previous:0.30.0 \
  --profile runtime-lifecycle-required \
  --evidence-dir target/docker-e2e/runtime-lifecycle-required
```

The previous image is mandatory; missing or invalid fixtures fail rather than
skip. CI builds v0.30.0 from its pinned, checksum-verified release archive;
there is no published v0.30.0 container tag. Release E2E uses its explicitly
selected, validated previous-release image or the same asset builder.
Both workflows reject missing or failed
required cases. The release attestation binds the lifecycle summary and its
hash to the candidate revision and image digest.

`make docker-e2e-validate` validates manifests and Python/mock oracles only.
It is not daemon execution evidence. Five synthetic old turns establish a
pagination boundary, not production-scale or long-running node coverage; a
shared offline credential profile does not establish real-provider safety or
performance. Keep real-model results, old-node operational evidence, and
same-condition performance baselines separate.

## Release real-LLM suite

`make docker-e2e` runs the core production-image suite against a real model.
The default route is:

```text
deepseek/deepseek-v4-flash
```

The real-model suite requires network access and provider quota; ordinary
pull-request CI instead runs deterministic scheduler and lifecycle daemon
gates in addition to manifest and Python-oracle checks. Each release candidate runs
the core cases plus all scheduler-tagged cases through the protected
`Release E2E` workflow. Scheduler cases run once with the canonical scheduler.
The runner retains `scheduler_engine="canonical"` in attestation evidence for
schema stability, but does not set the retired `HOLON_SCHEDULER` selector.
Each case uses a separate `holon serve` process, Docker volume, runtime
database, and evidence directory.

The release gate does not install scheduler manifest/preflight rows, stage
shadow authority, or import synthetic cutover evidence. It validates
canonical-only protocol assertions and records one consistent runtime schema
revision.

Run locally with a credential environment variable:

```bash
DEEPSEEK_API_KEY='...' \
make docker-e2e DOCKER_IMAGE=holon:release-candidate
```

Override the model explicitly when running a focused provider check:

```bash
HOLON_E2E_MODEL='openrouter/model' \
HOLON_E2E_CREDENTIAL_ENVS='OPENROUTER_API_KEY' \
OPENROUTER_API_KEY='...' \
make docker-e2e
```

Alternatively, set `HOLON_E2E_PROVIDER_ENV_FILE` or pass `--env-file` to an
untracked Docker env file with mode `0600`. The runner records only the
credential variable names and whether a file was used. It never records the
file path or values. The legacy `HOLON_E2E_DOCKER_ENV_FILE` and existing
`HOLON_LIVE_*` variables remain accepted during the compatibility period.

Pass `--config-file` or set `HOLON_E2E_PROVIDER_CONFIG_FILE` to seed a
non-secret Holon `config.json` into each case volume. The legacy
`HOLON_E2E_CONFIG_FILE` remains accepted during the compatibility period. Keep
credentials in the env file rather than the config file. The protected CI,
nightly, and release workflows expose the same split through repository
configuration:

- `HOLON_E2E_SCHEDULER_MODEL`: model route; defaults to the same
  `dashscope-token-plan/qwen-3.7` route used by `holon-trigger`.
- `HOLON_E2E_SCHEDULER_CREDENTIAL_ENV`: provider credential variable name.
- `HOLON_E2E_SCHEDULER_CONFIG_JSON`: optional non-secret `config.json` content.
- `HOLON_E2E_SCHEDULER_CREDENTIAL`: Secret containing the credential value.

The scheduled scheduler workflow compares the current revision with the
previous scheduled run and skips the expensive Docker matrix when no
scheduler-relevant code changed. Manual dispatch always runs.

The checked-in case definitions live in
`tests/e2e/docker/manifest.json`. The stable runner is
`scripts/docker-e2e.py`; `scripts/docker-live-acceptance.py` remains a
compatibility entry point. Run one case with:

```bash
python3 scripts/docker-e2e.py \
  --image holon:release-candidate \
  --skip-build \
  --case workspace-restart-lifecycle
```

Useful runner operations:

```bash
python3 scripts/docker-e2e.py --validate-manifest
python3 scripts/docker-e2e.py --list
python3 scripts/docker-e2e.py --suite core --tag restart ...
```

For an opt-in real-provider check of output observation and bounded input
consumption, run:

```bash
python3 scripts/docker-e2e.py \
  --image holon:release-candidate --skip-build \
  --profile output-input-live-acceptance \
  --model deepseek/deepseek-flash \
  --env-file /path/to/provider.env --config-file /path/to/config.json \
  --timeout 480
```

The command case observes a promoted command's large output and running EOF,
then verifies exact-wait model reentry with the original task creation fence.
Before releasing the command, it requires a persisted nonempty waiting Result
brief from `WaitFor(delivery=final)` and the active exact-task wait.
The input case verifies four original messages, their independently routed
replies, and agent-tail snapshot, cursor-follow, and `/dev/null` output. The
profile observes tool variation, but canonical owner, identity, attachment,
settlement, and output assertions remain mandatory. It does not replace the
deterministic shared-reply overflow and recovery tests.

Evidence is written below `target/docker-e2e/<timestamp>/`. Every run produces
`run.json`, `summary.json`, `junit.xml`, `secret-scan.json`, per-case results,
prompts, state snapshots, WorkItem read models, event pages, transcripts,
briefs, tool execution details, Git state, and container logs. Callback
capabilities are redacted at the write boundary. A final scan checks known
credential values, control tokens, bearer headers, and unredacted callback
URLs. Use `--keep-on-failure` or `HOLON_E2E_KEEP=1` only for explicit
interactive diagnosis.

When a candidate image is already published, use an immutable reference:

```bash
python3 scripts/docker-e2e.py \
  --image-digest ghcr.io/holon-run/holon@sha256:... \
  --previous-image holon-e2e-previous:0.30.0 \
  --skip-build \
  --suite core
```

The summary records the Git SHA, image ID and repository digest, requested
model route, manifest hash, timings, provider attempts, token usage, tool
counts, cleanup status, and previous image when supplied. A scheduler run also
writes `scheduler-acceptance-report.json`, which binds the result to the Git
SHA, immutable image digest, runtime schema revision, fixture corpus revision,
manifest hash, the canonical scheduler label, and per-case evidence identities.

### Browser-first setup and first task (opt-in)

`runtime-bootstrap-first-task` covers the browser-first onboarding path that
core release cases do not exercise: a brand-new node has no provider
credential and no default model, so `holon serve` starts in bootstrap mode and
serves only the `/settings` shell while redirecting `/` to `/settings`. The
case then completes the same setup the settings page performs through the
public HTTP contracts (`PUT /api/control/runtime/credentials/<profile>` and
`PATCH /api/control/runtime/config`), verifies the node leaves bootstrap mode
and serves the normal GUI at `/`, and finishes with a first real-model task
through the normal agent prompt path.

The case requires a real provider credential and is not selected by the
default `--suite core` run. The credential must not reach the container
environment, because any ready provider would disable bootstrap mode, so the
runner delivers it through the public set-credential API instead
(`credential_delivery: "api"` in the manifest). Supply the credential through
`HOLON_E2E_CREDENTIAL_ENVS` (for example `DEEPSEEK_API_KEY`) or through
`--env-file`; a single-entry env file is accepted.

```bash
DEEPSEEK_API_KEY='...' \
HOLON_E2E_CREDENTIAL_ENVS=DEEPSEEK_API_KEY \
make docker-e2e-bootstrap
```

```bash
DEEPSEEK_API_KEY='...' \
HOLON_E2E_CREDENTIAL_ENVS=DEEPSEEK_API_KEY \
python3 scripts/docker-e2e.py \
  --image holon:release-candidate \
  --skip-build \
  --case runtime-bootstrap-first-task
```

It runs against the same release image and through the same runner and
evidence layout as the rest of the release Docker acceptance suite, so it can
be added to a release run without a separate harness.

### Checked-in cases

#### `runtime-auth-model-delivery`

1. Verify the control readiness endpoint rejects a request without the bearer
   token.
2. Assert the configured model route is exact and provider fallback is
   disabled.
3. Ask the real model to run `holon agent get`, `holon work-item list`, and
   `holon task list` through `ExecCommand` or `ExecCommandBatch`; the
   equivalent agent and WorkItem/Task read tools are hidden in the shell
   profile.
4. Assert the CLI calls exit successfully with the active agent and JSON
   listings, plus one provider attempt, positive token usage, the exact
   winning model,
   successful tool events, a correlated assistant round, and one canonical
   marker brief.

#### `memory-agent-home-persistence`

1. Place a unique English/CJK marker in the isolated agent's `memory/self.md`.
2. Require the real model to call `MemorySearch`, use the returned real
   `source_ref`, and call `MemoryGet`.
3. Restart the service with the same persistent home volume.
4. Require `MemoryGet` with the exact same source reference and assert the
   marker remains available.
5. Keep AgentHome evidence separate from the mounted project workspace and
   scan all captured output for capability or credential leakage.

#### `workspace-restart-lifecycle`

1. Start `holon serve` in the production image with an isolated `HOLON_HOME`.
2. Attach a mounted Git repository through the authenticated HTTP control
   plane.
3. Ask the real model to inspect workspace state, switch to the repository,
   and create a managed worktree through the `holon workspace` CLI.
4. Restart the real container while retaining the home volume and workspace.
5. Ask the model to recover the registered execution root, switch into it,
   return to the canonical root, and remove it.
6. Assert successful `holon workspace` CLI calls in both `ExecCommand` and
   `ExecCommandBatch` receipts (no raw `git worktree`), persisted attachment
   state, a clean canonical repository, and exactly one remaining Git worktree.

#### `workitem-wait-restart-complete`

1. Ask the real model to create and pick one WorkItem with a fixed plan marker
   and todo list.
2. Require `WaitFor(wake=operator_input)` and assert the WorkItem is current,
   open, `needs_input`, and `waiting_for_operator`.
3. Restart the container with the same home volume and assert focus, wait
   state, and plan artifact survived.
4. Ask the model to rediscover the current item through the `holon work-item
   list` and `holon work-item get` CLI (the `ListWorkItems` and `GetWorkItem`
   tools are hidden in the shell profile), update its todos, and complete the
   exact same WorkItem.
5. Assert the CLI reads returned the same WorkItem, `UpdateWorkItem` and
   `CompleteWorkItem` succeeded, and the durable completion result contains
   the generated completion marker.

#### `runtime-bootstrap-first-task`

1. Start a fresh node with `HOLON_BOOTSTRAP=1`, no provider credential, and no
   default model, and assert `/` redirects to `/settings`.
2. Store the real provider credential through
   `PUT /api/control/runtime/credentials/<profile>` and persist the provider
   credential profile plus `model.default` through
   `PATCH /api/control/runtime/config`.
3. Assert the node leaves bootstrap mode, serves the normal GUI shell at `/`,
   and reports the configured model route as ready.
4. Run the first real-model task through the normal agent prompt path, require
   the expected tool, and assert the result brief contains the generated marker.

#### Scheduler release acceptance cases

The protected release run selects every case tagged `scheduler` and runs each
once in an isolated canonical process. The corpus includes:

1. `scheduler-task-wait-resume` validates autonomous scheduling, promoted task
   yield/rejoin, external wait-resume, exact completion delivery binding, and
   restart persistence.
2. Provider-failure retry, multi-WorkItem scheduling, external/operator waits,
   interjection, compaction, worktree isolation, child supervision, and
   checkpoint replay retain their real process and persistence assertions.
3. Every scheduler case requires the canonical execution, WorkItem, queue,
   task, and wait evidence appropriate to that scenario.

These cases validate the complete boundary:

```text
real LLM -> tool selection -> holon serve -> runtime persistence -> HTTP evidence
```

They complement the ignored Rust live tests, which construct `RuntimeHost`
directly and therefore do not cover image packaging, HTTP authentication,
container restart, or persistent Docker volumes.

### Release workflow

`.github/workflows/release-e2e.yml` is a protected manual workflow with two
jobs:

1. Build and push `candidate-<git-sha>` with OCI version, revision, and source
   labels.
2. Pull and test the resulting immutable digest in the `release-e2e`
   environment using `DEEPSEEK_API_KEY`, selecting all core cases and expanding
   scheduler-tagged cases with `--scheduler-matrix` in one attested runner
   invocation.

The manual dispatch must provide exactly one previous-release source.
`previous_image` is a full container image reference and is validated without
fallback; `previous_ref` is a release tag used to download the checksummed Linux
binary and build the local upgrade image. The resolved image, source kind, and
release ref are recorded in the run summary and attestation.

The E2E job has read-only repository/package permissions and cannot publish a
GitHub release, promote `latest`, or update Homebrew. Evidence is retained as a
workflow artifact. Its attestation embeds the machine-readable scheduler
acceptance report. The tag-triggered release workflow verifies that the
canonical scheduler suite passed against the same Git SHA, schema revision,
fixture corpus, and candidate digest before publishing, then promotes that
exact digest instead of rebuilding the container image.

## Phases

### Phase 0: image smoke

Implemented by `make docker-smoke` and run in CI.

1. Build the production Dockerfile.
2. Run `holon --version` inside the image and compare it with `Cargo.toml`.
3. Start `holon serve` with an isolated named volume and random host port.
4. Poll the authenticated `/api/control/runtime/readiness` endpoint.
5. Remove the container and volume on both success and failure.

This phase is a fast packaging and process-boundary gate, not a full runtime
acceptance suite.

### Phase 1: workspace main paths

The manual real-LLM suite covers the first restart/worktree path. A future
deterministic harness should expand coverage to:

1. Attach and switch a workspace, restart the service, and verify that the
   binding and active projection persist.
2. Spawn isolated child work that modifies files while leaving the canonical
   workspace unchanged.
3. Verify automatic cleanup of clean task-owned worktrees.
4. Verify retention and review metadata for dirty worktrees.
5. Run parallel tasks and multiple agents against conflicting occupancy and
   verify explicit, recoverable outcomes.
6. Read canonical and worktree files through the HTTP workspace API.
7. Reject traversal, symlink escape, stale execution-root generations, and
   unauthorized worktree artifact access.

### Phase 2: recovery and upgrade

Exercise:

1. Force-kill `holon serve`, restart it with the same home, and recover agents,
   WorkItems, tasks, waits, and workspace state.
2. Interrupt tool execution, task completion, and worktree cleanup at
   controlled points; reconciliation must not duplicate side effects.
3. Start `v0.30.0` against an isolated shared volume, complete a real
   deterministic agent turn, then start the candidate against that same
   volume. The required release case verifies schema migration provenance,
   preserved message/brief identities, and a successful post-upgrade agent
   turn.
4. Cover a locked database, missing workspace path, and orphaned worktree,
   verifying diagnostics and retention behavior.

### Phase 3: published artifact

After a tag release:

1. Pull `ghcr.io/holon-run/holon:<version>` by tag.
2. Run the same image smoke against the pulled digest.
3. Verify the OCI version/revision labels and image tag agree with the GitHub
   release tag.
4. Run the protected real-LLM core suite against the published digest.
5. Keep the protected pre-publish core gate aligned with the checked-in suite,
   and add deterministic recovery/upgrade cases as their failure evidence
   becomes stable.

## Host-only coverage

Keep a smaller host test lane for behavior hidden or changed by containers:

- `holon daemon start/status/restart/stop`
- Unix socket creation and cleanup
- host file ownership and permission behavior
- installation paths and downloaded tarballs
- platform-specific macOS behavior

Docker acceptance must not be reported as covering these boundaries.

## Pass criteria

- Tests exercise the compiled Holon process through supported CLI and HTTP
  interfaces.
- No default or CI test depends on the operator's local Holon home, a fixed
  port, or real cloud credentials. The opt-in live suite accepts only
  explicitly forwarded credentials.
- Every scenario is repeatable and cleans up resources after success.
- Failures retain enough bounded evidence to identify process logs, runtime
  state, and affected workspace artifacts.
- Phase 0 runs in normal CI. Later phases become release gates only after they
  are deterministic and have an explicit failure-artifact contract.
