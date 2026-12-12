# Contributing

Thanks for contributing to Holon. This file captures the baseline expectations for PRs and validation.

Joining through Winter of Code 6.0? Start with the [WoC contributor guide](docs/contributing/winter-of-code.md) to find a task, set up your fork, and ask a mentor for review.

## Pull Requests

- Write new PR titles and the subject lines of commits that land on `main` in
  English (for example, `docs: clarify the contributor workflow`). If you squash
  a branch, only the final commit subject needs to be in English.
- PR descriptions, issues, and review discussions can use English, Chinese, or both.
- Link the relevant issue or clearly describe the motivation.
- Summarize behavior changes and highlight any user-visible impact.
- Validation:
  - Required: `make ci`
  - Web GUI changes: `make web-ci` for the focused Vitest and production-build
    check used by the main CI job.
  - Runtime lifecycle, task, wait, SSE, or HTTP task changes:
    `make test-concurrent`
  - CLI, HTTP, OpenAPI, or model tool contract changes:
    `make snapshots-refresh`, review the diff, then run `make snapshots-check`.
  - Run focused `cargo test ...` commands for the Rust modules or integration
    tests touched by the change when a full test run is too broad.
  - If you cannot run a required check, state why in the PR description.
- If automation changes, mention the workflows touched under `.github/workflows/`.

## Development Commands

Web GUI development and validation require Node.js 24 LTS. The root `.nvmrc`
selects the supported version.

```bash
# Run local CI, including Web GUI checks and all independent Rust crate tests
make ci

# Run just the independent Rust crate tests (all by default)
make test-crates
make test-crates CRATES='holon-inbox holon-http-api'

# Filter only the independent crate step; all other local CI gates still run
make ci CRATES=holon-inbox

# Build main CLI
make build

# Run Web GUI Vitest and the production build after one clean install
make web-ci

# Run Rust tests
make test

# Run selected runtime lifecycle integration tests with Rust's default threads
make test-concurrent

# Stress the core concurrent lifecycle suite; stops at the first failure
make test-concurrent-repeat CONCURRENT_REPEATS=3

# Check all checked-in Rust-generated snapshots
make snapshots-check

# Refresh all checked-in Rust-generated snapshots after an intentional change
make snapshots-refresh

# Run the baseline and configured-provider live smoke tests
make test-live

# Run focused provider/runtime live suites when their credentials are configured
make test-live-openai
make test-live-anthropic
make test-live-codex
make test-live-xai
make test-live-images
make test-live-runtime

# Check formatting
make fmt

# Type-check without producing binaries
make check
```

`make test-crates` discovers independent crates from `crates/*/Cargo.toml` and
runs their regular locked tests, including integration and doc tests where
available. It runs `holon-runtime` through the two memory-bounded runtime-only
shards and `decision-local-onnx` with default features. It does not enable
ignored, live, or optional model-evaluation tests.

`CRATES` takes exact, space-separated crate names. Repeated names run once;
an empty value or unknown name fails before any independent crate test starts.
Omit `CRATES` for the full crate list. GitHub CI's change-based selection is
unchanged and does not limit the local crate list.

## Crate publishing

Holon releases distribute the CLI and daemon through GitHub Release assets and
container images. Set `publish = false` in the application and internal crate
manifests. The standalone `holon-model-client` library and the `decision-*`
libraries can be published independently for third-party Rust consumers.
Keep their Cargo dependencies on publishable packages.

## Reference Docs

- `AGENTS.md` is the source of truth for repository-specific guidance; `CLAUDE.md` exists as a pointer for Claude Code and other agent tooling. For deeper contributor references, see `docs/development.md`.
