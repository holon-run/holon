# Compile-time library test groups

The runtime library's inline tests use private APIs and shared fixtures. A test-name
filter runs after compilation, so splitting only the libtest command line does
not reduce the memory needed to compile its complete test binary.

`build.rs` reads `HOLON_LIB_TEST_SHARD` and declares the
`holon_lib_test_shard = "a" | "b" | "c" | "d" | "e"` cfg values. With no selector, or
`all`, all five values are enabled and ordinary local commands retain the full
suite. Invalid selectors fail the build. This selector changes no production
behavior and does not set dependency-wide `RUSTFLAGS`.

Most tests in `runtime` belong to `a`. Group `e` owns the `runtime_db`
transaction, control transition, task result settlement, and Task fixture
tests. The remaining database tests belong to `b`. HTTP handler, route,
OpenAPI, and status inventory tests run in `holon-http-api`. The route tests
use runtime fixtures enabled through the `http-test-support` feature.
`LIB_C_OWNERS` lists the remaining owners in `c`. The other top-level
modules belong to `d`. Shared fixtures retain their private paths. Tests are
gated individually when a whole module cannot be gated.
The two-thread libtest setting applies to both crates.

Partial libtests retain helper-only modules and mixed modules exporting fixtures.
This includes exported inherent `impl` methods and the full ancestor paths of
nested helpers, even when retaining an ancestor exposes another test module.
Their unselected callers necessarily leave unused imports and dead code; only
these two lints are allowed in the partial test crate. Production builds and the
default complete test crate retain the original lint policy, including
`-D warnings`. No other lint is relaxed.

For full sweeps the `lib-a` CI job runs `a`, `c`, and `e` in sequence. The `lib-b`
job runs `b` and `d` in sequence. Scheduling the smaller transaction build in
`lib-a` uses time available in the shorter job. Each group is compiled before
enumeration, and CI logs the listing command's elapsed time and peak RSS.
The runner rejects empty lists, duplicate names, and tests outside their group,
including a new ungated test that would otherwise run in all five groups.
It saves the runtime lists as timing artifacts for union and overlap verification.
`verify-lib-lists --baseline <runtime-name-list> --directory <list-directory>`
compares all five lists with a baseline runtime libtest enumeration and
rejects missing, extra, or duplicate names.

For core runs, two additional selectors, `core-a` and `core-b`, each compile
the contract modules and fixtures of one job. This keeps both jobs parallel
while avoiding repeated compilation of the runtime within a job. A compact
binary covers the unchanged groups in a multi-group job. A group needing full
coverage or directly edited tests retains its original binary and is excluded from the
compact selection. The same contract resolver selects exact names in both
layouts. Full CI jobs enumerate their compact binary once to check name parity,
including tests added inside an existing contract module. The default `all`
selector still enables only the five original groups.

The application library and binary unit tests run together after runtime tests
in `lib-b`. One Cargo invocation shares their dependency build and
uses the complete application test targets. CI logs its elapsed time and peak RSS.

The two library test jobs own all five groups. Root PR builds link the
application binaries and let test jobs link their own test targets.
For root PRs outside the CLI-only scope, Clippy checks all targets in both
packages with the explicit `all` selector. Rust compiler warnings fail the job.
Clippy suggestions stay advisory. Shared build inputs, explicit Full, daily and
manual runs also invoke `cargo check --locked --all-targets` under `-D warnings`.
Main pushes type-check application binaries. Daily and manual sweeps keep
the staged all-target build with `lib-a` covering group `c`. Intermediate Rust
sweeps execute the test matrix and concurrent tests only.

`make build` first compiles the production library, then the selected libtest
from `holon-runtime` without running it, and then compiles the application
with `cargo build --all-targets`. The workflow sets
`SKIP_RUNTIME_LIBTEST_BUILD=1` when `lib-a` covers the libtest build.
Staging the commands separates the two large Rust targets
without reducing Cargo's job count or dropping targets. The build script watches
existing Git paths resolved by `git rev-parse --git-path`, including worktree
HEAD and common refs, rather than nonexistent `.git/HEAD` paths that invalidate
Cargo's cache on every invocation. These scheduling/cache fixes still require
the original constrained cold-build verification before any memory claim.

When adding a test module, use its owner's existing cfg; a new top-level
subsystem defaults to `d`. Tests added within a gated module inherit its group.
Do not add `ignore`, remove assertions, or increase resource/time budgets to make
a group pass. Compare peak memory with the full test coverage preserved under
the same compiler profile and resource limits.
