# Golden-DB historical snapshots

Desensitized, minimal SQLite snapshots of the runtime database at
historical schema cross-sections, checked in for the PR-CI replay gate
`tests/golden_db_recovery.rs` (#4716). They exist because the shapes that
repeatedly broke upgrades on real nodes (#4429, #4668, #4694, #4698) were
written by *old versions of the code* and never by the current test suite:
unit tests synthesize regular rows on empty databases, which is precisely
what these snapshots are not.

## Inventory

| File | Cross-section | Provenance | Covers |
| --- | --- | --- | --- |
| `v46_queue_head_era.sqlite` | v46 (retired-scheduler predecessor, the old `EXPECTED_SCHEMA=46` baseline) | constructed at v46 against the era's real table DDL | long-chain 46→HEAD migration on a clean-shutdown library: completed turn, open WorkItem + settled attempt, repeating timer, resolved wait, completed task with settlement, retry-parked deletion job; v47 destructive scheduler drop must pass the recovery fixed point |
| `v95_deep_lineage_era.sqlite` | v95 (pre `qualified_input_evidence`) | constructed at v95 (business rows at v93, v94/v95 through the real migration chain so the backfill freezes the seeds) | #4429 deep turn→message→turn lineage (depth 70 > retired 64 closure), settled attempt with its reciprocal outcome, open work item, completed task settlement, resolved wait; v96 must capture the live seed normally. The #4694 unprovable-attempt shapes deliberately stay out of the replay surface: they fail closed at RuntimeHost startup pending the documented operator preparation, and the v96 degrade-not-abort ruling stays covered by `input_evidence_snapshot_tests` |
| `v123_interrupted_turn_drift.sqlite` | v123 (pre v124 repair) | host-driven world (real Stub dispatch round, business Stop, clean shutdown, typed cold fixture), then a real crash mid-dispatch on a detached handle (pick, claim, admit, durable advance, stranded registration, dropped without settling), then exact rewind from HEAD (v124 is DDL-free) | #4698 crash shape: in-flight interrupted attempt bound to an open WorkItem with durable revision 2 + attribution while the registration stays at 1, plus a pre-queued input that only dispatches after convergence; #4675 stale frozen Turn fingerprint covering the pre-terminal payload; retry-parked deletion job. Startup recovery must interrupt and converge (PR #4705), v124 must re-freeze, and the agent must still execute |

`manifest.json` is the verification checklist record: schema version,
sha256, size, row counts, and provenance for each file.

## Regeneration

Regeneration is a dev procedure, never a CI step:

```
GOLDEN_DB_REGEN=1 RUSTFLAGS='--cfg holon_lib_test_shard="d"' \
  CARGO_TARGET_DIR=<shared-target> cargo test \
  --manifest-path crates/holon-runtime/Cargo.toml --locked --lib golden_db
python3 scripts/golden_db/verify.py --update
```

The generator lives in
`crates/holon-runtime/src/host/tests/golden_db_fixture_tests.rs` (plus the
per-snapshot `golden_db_scenarios_*.rs` files). Regeneration is a
procedure, not a byte-stable function: backfills and host bootstrap stamp
wall-clock times, so digests change on every run. The semantic contract is
what CI checks — the replay gate migrates, recovers, cold-starts, and
dispatches whatever files are checked in, and `verify.py` validates them
against this manifest.

## Desensitization policy

Nothing in this directory may contain production database content, user
configuration, credentials, absolute paths, or real conversation text. The
snapshots are synthetic by construction: all business content uses fixed
`golden …` markers, timestamps are fictional constants, and agent ids are
`golden-agent-*`. `scripts/golden_db/verify.py` enforces the checklist on
every CI run (see `tests/test_golden_db_verify.py`):

* `PRAGMA integrity_check` / `foreign_key_check` clean;
* declared cross-section equals `user_version` and the applied
  `schema_migrations` history;
* no text column contains home paths, temp paths, credential-shaped
  tokens, emails, or the operator's account name (the host-driven v123
  world rewrites its scenario tempdir onto the stable `/golden-home`
  placeholder before the file is cut);
* content-bearing columns carry the synthetic marker;
* single-file size budget of 768 KiB and no `-wal`/`-shm`/`-journal`
  sidecars.

## Size budget

The issue requires "单文件百 KB 级" (hundreds-of-KB per file). The budget
is enforced at 768 KiB by `verify.py`. The floor is structural: the
host-driven v123 world carries the era's full 170-table DDL (~190 KiB of
`sqlite_schema`) plus the migration ledger on top of a one-round world
plus a crashed second round, so it checks in at ~750 KiB; the synthetic-era snapshots stay at
200–484 KiB. VACUUM with 512-byte pages in the generator keeps every
file as small as its cross-section allows.
