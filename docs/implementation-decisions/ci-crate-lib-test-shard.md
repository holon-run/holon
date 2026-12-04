# CI: independent crate lib tests live in the `crates` Rust Test shard

## Choice

`scripts/ci_test_shards.py` gained a `crates` Rust Test shard that runs
`cargo test --manifest-path <m> --locked --lib` once per
`crates/*/Cargo.toml`, enumerated by glob at run time with `CARGO_TARGET_DIR`
pointed at the shared root `target/` directory. `holon-runtime` is the only
exclusion because the lib-a/lib-b compile groups already own its library
tests. `holon-domain` keeps the `error-sanitization` feature flag that
`ci_rust_selection.crate_command` also applies.

## Reason

Independent crates are standalone packages — path dependencies of the root
package, not workspace members — so the root-level `cargo metadata` behind
the shard script's target enumeration cannot see them. Before this shard,
crate lib unit tests only ran through the path-selection job
(`ci_rust_selection.py run test`) on non-push events, which meant a
regression was missed whenever the changed paths did not select that crate,
and main pushes ran no crate lib tests at all (#4882).

## Preserved boundary

- Coverage is complete by construction: a newly added crate is picked up by
  the glob without registration. `validation_problems` pins the exclusion
  set to exactly `holon-runtime`, rejects non-existent exclusions, and
  rejects manifests without a lib target, so future crates cannot be
  silently skipped.
- The selection-based `Check or test independent Rust crates` step is
  unchanged; it still runs selected crates' full test targets, including
  their `tests/` integration binaries, on pull requests.
- The `runtime_tests_only` and `cli_only` selection paths still narrow the
  Rust Test matrix; neither path can affect independent crate lib tests,
  because crates never depend on the root package or runtime test files.
