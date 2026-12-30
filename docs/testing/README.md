# Writing and reviewing Holon tests

Start with two questions: **What could go wrong for the caller? How would this
test know?** A caller can be another crate, a protocol peer, a recovering
runtime, or a person. The answer determines both the test layer and the
expected result. Do not add a test just because a function was added.

## Choose the boundary

| What must hold? | Where and how to check |
| --- | --- |
| A rule or state transition | Use a unit test with an explicit input and outcome. Use a table for genuinely different boundaries; label each row so a failure identifies the case. |
| Two components agree on a protocol or persisted state | Exercise the actual boundary: inspect what a peer receives, or reopen a temporary store and read the record. A mock write call cannot prove that the record survives reopening. |
| The whole user path is wired together | Use one end-to-end scenario that crosses the required components. Keep the permutation matrix in lower-level tests; do not make a live service the default fixture. |
| A reported bug stays fixed | Reproduce its observable symptom at the lowest sufficient layer. Identify the old failure or a small counterexample that distinguishes correct and incorrect behavior. |

For example, to test that progress is forwarded **before** a final reply, have
a test peer send one update and withhold the reply. The subscriber must receive
the update while the reply is withheld; then release the reply and check that
it is delivered once. Use explicit synchronization and a bounded wait, not a
sleep. Asserting that an internal `emit` method was called also passes if all
updates are buffered until the end. Here ordering is the contract; the choice
of queue is not.

## Rust test files

For a unit test of `src/foo.rs`, declare the child module in that file and put
the test body in `src/foo/tests.rs`. The child can use `super::` to access
private items. A large suite can declare further modules in `tests.rs` and
place their bodies in `src/foo/tests/`. Keep private helpers there too.

```rust
#[cfg(test)]
mod tests;
```

In `holon-runtime`, preserve the existing shard and compact Core gates on the
declaration. For example, extracting an inline `mod acp_driver_tests` from
`runtime/acp.rs` keeps the name `acp_driver_tests` and places the body in
`runtime/acp/acp_driver_tests.rs`. Keep nested modules, relative fixture
paths, and test names working. Check the [runtime tiers](core-test-tiers.md)
and [selection rules](../implementation-decisions/ci-rust-dependency-selection.md)
before changing ownership. Shared fixtures may need broader visibility across
shards. Keep exported `test_support` features in the dependency graph.

PR CI checks inline `tests` and `*_tests` modules and explicit `#[test]` and `#[tokio::test]` functions.
It compares names and counts per source file against the merge commit's first parent.
Existing inline tests can be edited or removed. New names, including renames
and moves to other implementation files, must use dedicated files. The check
covers root and crate `src/` trees and does not expand macros. The convention
also applies to generated cases. Run it locally after committing changes.

```sh
python3 scripts/ci_rust_selection.py check-layout "$(git merge-base origin/main HEAD)"
```

## Review existing tests as a group

1. Pick one behavior in one module. Run its focused tests on the baseline and
   check that the filter ran the intended cases. Group by risk, not by filename
   or similarity of setup. Look up linked bugs before discarding odd cases.
2. **Keep** a distinct failure mode. **Merge** cases with the same setup and
   contract only if each distinct boundary still has a named, diagnosable
   check. **Rewrite** tests whose expected value runs the same algorithm as the
   implementation: use a small worked example or an independent invariant.
   **Remove** only with a named surviving check on the same boundary or a
   recorded decision that the behavior is obsolete. If unsure, keep the case.
3. Keep the cleanup diff test-only. For a disputed rewrite or removal, show
   that a known regression or one temporary, never-committed wrong behavior
   makes the surviving test fail for the intended reason; restore it and rerun.
   Explain which correct refactor no longer needs matching edits to the test.
   Compare setup, duplicate logic and failure clarity before and after.

Shared fixtures alone do not make risks equivalent. In particular, preserve
distinct recovery, concurrency, isolation and compatibility failures. A resource
bound or order of operations can itself be a contract: establish why before
removing its check. A green run, unchanged coverage, fewer tests, or faster CI
is supporting evidence, not proof that the right failures are still caught.
Record non-obvious decisions in the PR; no per-test form is required.

## Runtime test tiers

Runtime PR checks run the core contracts and tests in changed modules.
Sensitive changes and edits to tests can promote groups to full. Local Cargo
tests, nightly and manual sweeps, and Beta candidate checks use full coverage.
See [contract ownership and local commands](core-test-tiers.md) when adding
a startup, delivery, authorization or recovery contract.

## Existing fixtures and acceptance procedures

Fixture configs that reach the default agent load through
`holon_runtime::test_env::load_fixture_config` instead of
`AppConfig::load_with_home`. A temporary home isolates files only: a hosting
runner that exports `HOLON_AGENT_ID` would otherwise mark the fixture default
identity as explicit, and `default_runtime()` refuses to start it. Tests that
verify environment parsing or the explicit-identity refusal keep the real
loader and control the environment themselves.

- [Explicit task-ready fixtures](task-fixtures.md)
- [Isolated task-result recovery](task-result-recovery-acceptance.md)
- [Isolated fallback storms](fallback-storm-acceptance.md)
- [Docker release acceptance](docker-acceptance.md)
- [OIDC authentication](oidc-authentication-case.md)
- [Live LLM baseline](live-llm-baseline.md)
