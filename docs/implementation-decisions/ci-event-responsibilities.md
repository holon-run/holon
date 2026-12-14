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

The [selector](../../scripts/ci_rust_selection.py) enables the ONNX check for
decision-core, decision-local-onnx and decision integration changes. Recovery
checks cover the runtime entry point, recovery controller, scheduler executor,
task reducer and settlement paths. The recovery-acceptance label also opts
root PRs into the feature check. Shared inputs, explicit Full and platform
sweeps exercise both features. Indirect changes outside these paths rely on
those wider runs. The intermediate six-hour Rust runs cover tests only.

## Scheduler acceptance images

For PRs that build the application without a dedicated Docker job, Rust build
packages its own binary into the final stage of the production Dockerfile.
Use the release Linux runner baseline for glibc compatibility. Build Web and
App SDK assets first and enable `holon-server/embed-assets` so debug builds can
serve them outside the checkout. The binary must report the clean PR merge
revision and pass container readiness before artifact upload. Only this
dev image sets a 16 MiB Rust worker stack. The unoptimized child supervision
path exhausted the default Tokio worker stack on #5313. Docker-scoped root
PRs exercise that case on the dev image as well as running release E2E.

Scheduler E2E consumes that image from the same run. Its scheduler, lifecycle
and task-result tests and revision checks remain mandatory. This uses a dev
profile for ordinary PR feedback. Docker-scoped PRs, daily and manual full
sweeps retain the separate release image. No PR image is published.

Verification:

`python3 -m unittest tests.test_ci_timing tests.test_ci_test_shards
tests.test_build_script tests.test_ci_event_matrix` checks the static event
matrix and executes the actual mixed shell/Makefile commands with stubbed
tools, including injected build failures. Run `actionlint
.github/workflows/ci.yml` as well. These are not real GitHub event, compiler,
Gradle, Docker or Apple-platform results; report those separately.
