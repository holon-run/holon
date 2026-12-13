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

## Existing fixtures and acceptance procedures

- [Explicit task-ready fixtures](task-fixtures.md)
- [Isolated task-result recovery](task-result-recovery-acceptance.md)
- [Isolated fallback storms](fallback-storm-acceptance.md)
- [Docker release acceptance](docker-acceptance.md)
- [OIDC authentication](oidc-authentication-case.md)
- [Live LLM baseline](live-llm-baseline.md)

## HTTP control runner pilot

The Linux CI `control` shard uses cargo-nextest 0.9.152. Run the same
integration targets locally from the repository root with Git on PATH.

```sh
cargo install --locked cargo-nextest --version 0.9.152
CI_CONTROL_NEXTEST=true make test-shard SHARD=control
```

For a Cargo comparison, run `make test-shard SHARD=control` without the
environment variable. Both commands select the existing control binaries,
including the real daemon cases. To isolate those cases for diagnosis, use
`cargo nextest run --locked --profile control --test http_control -E 'test(/^real_daemon_/)'`.
The other HTTP cases can also use Git through shared fixtures. On macOS,
if the worktree summary test times out, compare both runners with the
physical temporary directory path (`export TMPDIR="$(cd "$TMPDIR" && pwd -P)/"`).

The control profile runs one case per process, serially, with no retries.
It reports slow cases every minute and starts termination after three minutes.
Other tests continue after a failure. Inspect `target/nextest/control/junit.xml`
for case timings and failures. CI sums the case times for each target,
excluding runner overhead. The job timeout still bounds the whole shard.

The pilot leaves runtime libtest groups and ignored tests unchanged. Run
documentation tests separately with `cargo test --locked --doc`.
