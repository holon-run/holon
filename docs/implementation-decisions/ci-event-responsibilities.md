# CI event responsibilities

Pull requests keep path-scoped gates. The [runtime tier selector](../testing/core-test-tiers.md)
runs Core plus directly edited tests. Expanding an entire module for a production
change forced recompilation of large test binaries even for a handful of cases.

Main pushes preserve image publication, cache writes and the per-commit status
used by Beta Train. PRs and scheduled runs own test execution. Chromium P0 runs
on PRs, nightly and manual runs.

Daily CI at 02:40 UTC and manual CI retain the full platform matrix. Three
intermediate schedules at 08:40, 14:40 and 20:40 UTC run the Rust tests and
concurrent suite. The latest actual scheduled Rust result for the same SHA
can suppress duplicate work. Skipped jobs cannot prove coverage. A failed
lookup runs the tests. The CI Timing summary reports Rust status separately
from platform results.

| Component | Main push | PR / nightly / manual |
| --- | --- | --- |
| Rust | `cargo check --locked --bins` for root scope, selected crate checks for standalone scope | PRs link binaries and check all targets for root changes. Full sweeps also link benchmarks and examples. The crates shard tests selected packages. |
| Web | `make web` (including API, App and Conversation SDK builds) | `make web-ci` |
| Conversation SDK | `npm ci && npm run build` | `make conversation-sdk-ci` |
| Android | Existing APK/AAB tasks, without unit tests | Existing tooling/unit/screenshot/lint and packaging gates |
| Docker | Publish for image inputs | Image build, smoke and E2E validation |

On main, skip Docker only when the entire push is known to affect tests,
CI orchestration or Markdown documentation. These commits have no new
`main-<sha>` tag and leave `latest` unchanged. Keep shared fixtures, manifests,
mixed production changes and unavailable diffs on the existing build path.
Each push still has a CI result for Beta Train. PR Docker validation is unchanged.

The main-push check catches compilation failures but cannot establish logical
correctness. The daily all-target build still links tests and benchmarks.
Beta retains its candidate-specific runtime and E2E checks.

## Avoid repeating all-target checks on the scheduler path

Rust build produces the scheduler image. The separate Rust lint job checks
both application and runtime targets in parallel. For ordinary root PRs its
Cargo JSON stream distinguishes compiler warnings from advisory Clippy lints.
Both Cargo failures and compiler warnings fail the check. A Clippy invocation
can differ from rustc under conditional compilation, so keep the independent
strict pass for shared build inputs, explicit Full and platform sweeps.
Rust lint runs this pass and the selected feature checks after Clippy on the
same Ubuntu 22.04 baseline as Rust build. Each inherits `-D warnings` from the
job and remains blocking. Scheduler E2E can start when its image is ready
while Rust lint finishes. Both jobs must still succeed for a green workflow.

The [selector](../../scripts/ci_rust_selection.py) enables the ONNX check for
decision-core, decision-local-onnx and decision integration changes. Recovery
checks cover the runtime entry point, recovery controller, scheduler executor,
task reducer and settlement paths. The recovery-acceptance label also opts
root PRs into the feature check. Shared inputs, explicit Full and platform
sweeps exercise both features. Indirect changes outside these paths rely on
those wider runs. The intermediate six-hour Rust runs cover tests only.

## Scheduler acceptance images

For PRs that build the application without a dedicated Docker job, Rust build
compiles its PR binary once with the isolated `[profile.ci-scheduler]` profile
(`inherits = "release"`, `opt-level = 1`, `debug = false`, `lto = false`,
`codegen-units = 16`) and packages it into the final stage of the production
Dockerfile under the dedicated `holon:ci-pr-scheduler` tag and
`ci-holon-pr-scheduler-image` artifact. Use the release Linux runner baseline
for glibc compatibility. Build Web and App SDK assets first and keep
`holon-server/embed-assets` enabled so the binary serves embedded assets
outside the checkout. The binary must report the clean PR merge revision and
pass container readiness before artifact upload.

No `RUST_MIN_STACK` override is injected into `holon:ci-pr-scheduler`: the
container runs on the default Linux Tokio worker stack (2 MiB), matching
production. Controlled same-origin comparison on #5331 (`rustc 1.100.1`,
`265ccae91`) proved that unoptimized `dev` (`opt-level = 0`) binaries
deterministically overflow the default 2 MiB worker stack in
`scheduler-spawn-agent-supervision` across a non-recursive linear call stack
(~2.0 MiB across ~14 `poll()`/commit frames), whereas optimized builds pass
with zero recursion. Daily `main` scheduled runs warm `target/ci-scheduler/deps`
under a separate scheduler cache key. Main pushes save the check profile
under the existing build key, which Rust lint reads. Splitting the keys keeps
a check-only cache hit from preventing the scheduled job from saving optimized
dependencies. PRs only read caches and can build cold before the first
successful warm-up. Docker-scoped root PRs still exercise the isolated
`holon:ci-pr-scheduler` image on `scheduler-spawn-agent-supervision` in
addition to running release E2E on `holon:ci`.

Residual risk: switching PR scheduler acceptance to `[profile.ci-scheduler]`
does not reduce stack usage in unoptimized `dev` (`opt-level = 0`) binaries;
local `cargo run` / `dev` binaries executing `InvokeAgent` child supervision
under `rustc 1.100.1` remain susceptible to the default 2 MiB worker stack
limit unless run with an optimized profile or larger worker stack.

Scheduler E2E consumes `ci-holon-pr-scheduler-image` from the same run when
the Docker job is skipped. Its scheduler, lifecycle, task-result tests, and
revision checks remain mandatory, and `holon:ci` / `holon:e2e` /
`holon:recovery-acceptance` remain isolated. Docker-scoped PRs, daily and
manual full sweeps retain the separate release image. No PR image is published.

Verification:

`python3 -m unittest tests.test_ci_timing tests.test_ci_test_shards
tests.test_build_script tests.test_ci_event_matrix` checks the static event
matrix and executes the actual mixed shell/Makefile commands with stubbed
tools, including injected build failures. Run `actionlint
.github/workflows/ci.yml` as well. These are not real GitHub event, compiler,
Gradle, Docker or Apple-platform results; report those separately.
