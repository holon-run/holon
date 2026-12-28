# Rust CI dependency selection

PRs compare the checked-out merge commit with its first parent. Pushes compare
against the event's previous commit. If the diff or package declarations are
unavailable, Rust CI uses the full existing set of checks. Scheduled and
manual runs use the full Rust test set when due. See [CI event responsibilities](ci-event-responsibilities.md).

- Changes confined to a standalone crate's `tests/`, `src/**/tests.rs`, or
  equivalent `tests` or `*_tests` modules run that crate's tests. Exported
  `test_support` modules can affect consumers and use the dependency graph.
- An implementation change selects the owning crate and all transitive
  consumers via normal and build dependencies. A dev dependency selects
  its direct consumer's tests and ends propagation through that edge.
  Optional and target-specific path dependencies are included.
- Root integration test targets at `tests/*.rs` select the root suite.
  Only changing Rust files under `tests/support/` selects the integration and concurrent tests.
  Markdown under `docs/` and JS, TS, JSX, TSX and CSS sources under
  `web-gui/app/src/` do not expand the Rust selection. Web changes retain
  their own Web checks and main image publication even alongside isolated
  crate tests. The embedded `runtime/session-events.ts` contract selects
  its group c test explicitly. The six JSON files listed in `ROOT_SNAPSHOTS`
  are read by root integration tests. They select the root suite and preserve
  the standalone packages selected by other changed files. Unrecognized JSON
  and generated assets remain shared inputs. Add any new embedded sources to
  the selector and Rust workflow filter together.
- Cargo manifests, lockfiles, and changes outside known ownership paths
  select all Rust packages. Runtime tests still default to Core.
- Changes affecting the root package retain the existing checks and
  `lib-a`/`lib-b` compile shards. An isolated crate test change skips the
  root suite, daemon-based Web and automatic scheduler gates, and shared SDK
  job. Explicit E2E labels still work.
- PRs test selected standalone crates once in the [crates shard](ci-crate-lib-test-shard.md).
  Standalone-only pushes check them. Root pushes check application binaries. Domain
  enables `error-sanitization`. The ONNX crate runs its default tests and
  the root feature check covers the optional integration.

Changes confined to `src/cli.rs`, `src/tail.rs`, and their Rust submodules
build and check the application. The `lib-b` job runs the application
library and binary unit tests in one Cargo invocation. The CLI integration job
runs `FOCUSED_CLI_TARGETS`, including tail and daemon recovery. The application
still builds its runtime dependency and exercises the production binary
through the existing downstream gates.

In the full integration matrix, `control` covers the control plane, daemon
lifecycle and worktree tests. `cli` adds command-surface tests to its focused
set. Both CLI selections run the six snapshot checks in `make snapshots-check`.
Keep `http_apps` and `mcp_event_plugin` in `misc` with their SDK and plugin
setup. New integration targets default to `misc`. Rebalance using both Cargo
build time and per-target execution time because each test binary also costs
link time. The serial suites keep one test thread per binary.

Changes confined to runtime test files with a single explicit compile
group select that group on PRs. Edited tests are resolved against its compiled
inventory. Main pushes skip those tests. The selector walks external module
declarations from `src/lib.rs` and indexes their parents once per plan.
It follows ordinary modules and local literal `#[path]` overrides even when
the module and file names differ. A path-loaded file resolves its children
relative to its containing directory. The whole chain must have a single
parent at every step, a test gate and one compatible compile group.
For example, the `input_consumption_p1` module declares `a` and `core-a`,
so editing that suite alone selects group `a` in `lib-a`.
Shared fixtures without a unique group, `mod.rs` edits, `include!` fragments,
ambiguous ownership and mixed scopes keep the broader selection.
The matrix keeps the established shard names and memory budgets. Nightly
and manual runs still build and test the complete set.
