# Startup Readiness Regression Fixture & Release Benchmark (#5317)

Deterministic, isolated startup-readiness benchmark harness and fixture generator
for tracking Holon `serve_startup` → HTTP `healthy=true && startup.phase=ready`
(#5315, #4481).

## Isolation & Safety Guarantees

- **Isolated temporary `HOLON_HOME` only**: every fixture template and every measured
  round runs inside a fresh temporary directory with a stripped environment (`HOME`,
  `HOLON_HOME`, `HOLON_WORKSPACE_DIR`, `HOLON_SOCKET_PATH` all scoped to that temp dir).
- **Loopback + local mock provider only**: binds `127.0.0.1:0` and uses a local
  loopback OpenAI Responses mock server. Real workspaces, external channels,
  production databases, and `--desktop-integration` are never touched.
- **Timeout & abnormal-exit cleanup**: every spawned `holon serve` runs in its own
  POSIX process group (`start_new_session=True`). Timeouts, `SIGINT`, `SIGTERM`, and
  errors kill the process group (`SIGTERM` → `SIGKILL`) and remove temporary dirs.
- **No host-wide cache clearing**: OS page cache state is reported explicitly as
  `unknown (not dropped; host-wide cache clearing is forbidden)`. Round 1 (`first_run`)
  and rounds `2..N` (`repeated_ok_median`) are separated in the summary.

## Minimal Comparison Matrix

`--profile matrix` runs five deterministic cells (seed `5317` by default):

| Cell ID | Active Obligated | Deleted Historical | Interrupted Turns | Extra Completed History | Purpose |
|---|---:|---:|---:|---:|---|
| `active25-del0-int0-hist0` | 25 | 0 | 0 | 0 | Fixed active baseline (0 deleted) |
| `active25-del1000-int0-hist0` | 25 | 1,000 | 0 | 0 | 1k deleted identities; paired 0-interrupted & 0-history control |
| `active25-del10000-int0-hist0` | 25 | 10,000 | 0 | 0 | 10k deleted identities growth |
| `active25-del1000-int7-hist0` | 25 | 1,000 | 7 | 0 | 7 interrupted turns pending checkpoint settlement (vs 0) |
| `active25-del1000-int0-hist2500` | 25 | 1,000 | 0 | 2,500 | Unrelated completed turns & done checkpoints growth |

Every active obligated agent owns an active future timer, an open work item, a live
timer-backed wait condition, and completed turn/checkpoint history. Every deleted
historical identity satisfies the deletion lifecycle and retired identity reservation
contracts (`agent_identities.status='deleted'`, `agent_identity_reservations.reservation_state='retired'`,
`agent_deletion_jobs.status='completed'` + `phase='finalize'` + `residue_verified_at`,
zero active obligations), verified alongside offline `holon daemon validate-startup --json`.

Each measured round restores an **independent copy** from the unconsumed fixture
template. A separate **second-boot idempotency** run boots the settled round-1 home
a second time and asserts zero new interrupted turns, zero queue changes, and zero
duplicate recovery events.

Use `--profile small` for fast smoke runs or `--cells <id1,id2>` to run large cells
on demand.

## One-Command Two-Binary Comparison

Build release binaries into isolated target directories (`<= 8` jobs):

```sh
CARGO_TARGET_DIR=/tmp/holon-target-base CARGO_BUILD_JOBS=8 RUSTFLAGS="-D warnings" \
  cargo build --release --bin holon -j 8
```

Run the same unconsumed fixtures against a baseline binary and an optional candidate
binary (`--rounds >= 3`, alternating binary order across rounds):

```sh
python3 benchmarks/startup-readiness/run.py \
  --baseline-bin /abs/path/to/baseline/holon \
  --candidate-bin /abs/path/to/candidate/holon \
  --profile matrix \
  --rounds 3 \
  --seed 5317 \
  --output /abs/path/to/fresh-output-dir
```

Omit `--candidate-bin` to collect a single-binary baseline. Outputs `report.json`
(raw per-round JSON, medians, provenance, and separate anomaly buckets) and
`report.md` (human-reviewable table).

## Reported Metrics & Anomaly Separation

- **Separate readiness milestones**:
  - `first_probeable_ms`: spawn → first HTTP response from `/health`.
  - `healthy_ready_ms`: spawn → HTTP 200 with **`healthy == true` AND `startup.phase == "ready"`**.
    HTTP 200 while `reconciling` or `healthy == false` is counted in
    `reconciling_observations` and never treated as ready.
- **Per-phase breakdown** (parent and child timings listed separately, never double-counted):
  - `storage_prepare`, `host_init`, `durable_reconcile` (plus subphases
    `control_obligations`, `startup_scope_selection`, `startup_recovery_tx`,
    `startup_checkpoint_settlement`, `stale_wait_scan`, `stale_wait_commit`,
    `task_stop_sweep`), `agent_list_publication`, `candidate_discovery`,
    `agent_recovery`, per-agent `activation` / `bootstrap_wait` aggregates, and
    `default_activation`.
  - Forward-compatible with `#5316`: any newly added `holon::startup` phases and
    `state="counters"` fields are captured automatically under `additional_phases_ms`
    and `phase_counters`.
- **Peak RSS**: kernel `VmHWM` (KiB / MiB) from `/proc/<pid>/status`.
- **Anomalies listed separately** from medians: `missing_rounds`, `timeouts`,
  `errors`, and `isolated` (quarantined agents during startup). Exit code is non-zero
  if any round is missing/failed/timed out/isolated or if any 2nd-boot idempotency
  check fails.

## Verification Commands

Runner unit tests and abnormal-exit (timeout & `SIGTERM`) process-group cleanup tests:

```sh
python3 -m unittest discover -s benchmarks/startup-readiness -p 'test_*.py' -v
```

Regular small-sample Rust regressions (asserting counts/state/idempotency, never wall clock):

```sh
RUSTFLAGS='--cfg holon_lib_test_shard="d"' \
  cargo test --manifest-path crates/holon-runtime/Cargo.toml --lib \
  startup_regression_small_matrix_preserves_counts_and_second_boot_idempotency

cargo test --test daemon_listen_first_startup \
  listen_first_small_fixture_reconciles_independently_and_second_boot_is_idempotent
```

## Checked-In Sanitized Baseline

See [baseline-2026-12-14.md](results/baseline-2026-12-14.md) and
[baseline-2026-12-14.json](results/baseline-2026-12-14.json).
