# Runtime DB Legacy Schema Retirement Sequencing

## Context

After retiring the dual-scheduler rollout and shadow qualification tables (`v125`–`v134`), `runtime.sqlite` still carried two distinct classes of legacy schema and upgrade compatibility baggage (#5492):

1. **Inert pre-`v134` audit/rollout tables** that are no longer read or written anywhere on the `v134+` runtime hot path (`input_evidence_ownership_audit` with ~896k historical rows in production snapshots, `brief_created_linkage_uncertain`, `scheduler_rollout_command_results`, `working_memory_deltas_unscoped_legacy`, and `event_history_acks`), plus an unindexed `turn_records` `MATERIALIZED` scan in `backfill_legacy_dispatch_seals` that ran on every `RuntimeDb::open_and_migrate`.
2. **Pre-`v134` migration steps (`v25`–`v134`) and `RuntimeBackfill` handlers (`v94`–`v133`)**, alongside live transitional continuity/repair tables (`agent_episode_continuity`, `episode_continuity_*`, `dispatch_memory_legacy_dispatches`, `dispatch_memory_retired_handoffs`, and `source_revision_repair_blocks*`).

## Decision

1. **Consolidate dead-table retirement into a single `v143` migration (`retire_dead_legacy_tables`) and gate `backfill_legacy_dispatch_seals` once per database**:
   - Drop the 5 verified-inert tables (`input_evidence_ownership_audit`, `brief_created_linkage_uncertain`, `scheduler_rollout_command_results`, `working_memory_deltas_unscoped_legacy`, `event_history_acks`) in one schema version bump (`v143`) so upgrading nodes create at most one `runtime.sqlite.schema-upgrade.*.bak` backup after retention and hot-path receipt slimming have reduced database size.
   - Drive `backfill_legacy_dispatch_seals_tx` from `agent_states` primary-key lookups into `turn_records(turn_id)` instead of materializing all historical `turn_records`, and record `legacy_dispatch_seals_backfilled_v1` in `runtime_metadata` so `RuntimeDb::open_and_migrate` skips repeat scans on subsequent daemon startups.
2. **Sequence `PUBLISHED_MIGRATION_FLOOR >= 134` and `v94`–`v133` `RuntimeBackfill` deletion for `v0.65.0` (after `v0.64.0` stable ships)**:
   - Latest stable release `v0.63.0` is at schema `v124` (`< v134`), and CI replay gates (`tests/golden_db_recovery.rs`, Docker previous-release upgrade from `v0.30.0` / schema `25`) exercise direct `< v134 -> HEAD` upgrades.
   - Raising `PUBLISHED_MIGRATION_FLOOR` to `134+` and deleting the `v94`–`v133` `RuntimeBackfill` upgrade modules (~13.5k LOC) is deferred until `v0.64.0` stable establishes a `>= v134` published upgrade floor.
   - `agent_episode_continuity` / `episode_continuity_*`, `dispatch_memory_retired_handoffs`, and `source_revision_repair_blocks*` remain active runtime contracts on `v143` and are intentionally retained.
