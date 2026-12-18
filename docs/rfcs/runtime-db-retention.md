---
title: RFC: Runtime SQLite Retention And Space Reclamation
date: 2026-07-18
status: accepted
handle: rfc-runtime-db-retention
---

# RFC: Runtime SQLite Retention And Space Reclamation

## Summary

Holon provides an opt-in, bounded maintenance policy for the largest
append-oriented tables in `runtime.sqlite`:

- `audit_events`;
- `transcript_entries`;
- `tool_executions`;
- `model_requests`;
- orphaned `conversation_source_revisions` (keeping one `RetentionGap` witness
  row per surviving turn);
- settled `input_mutation_receipts` (together with matching
  `dispatch_memory_auto_commands`);
- terminal `queue_entries` (`processed`, `aborted`, `dropped`).

The attempt-level usage ledger (`usage_attempts`, see
[`runtime-usage-ledger`](runtime-usage-ledger.md)) also runs through this pass.
It is append-only usage state rather than evidence, so it is bounded only by its
own age window and row floor and has no strong-root protection.

Retention is disabled by default (`runtime.retention.enabled = false`) and runs
only when explicitly enabled by the operator (`runtime.retention.enabled = true`).
When enabled, a row is eligible only when
it is older than the table's age window and is outside the configured minimum
row floor. Active runtime evidence, active WorkItem references, context
episode references, pending memory-index outbox sources, and a recent completed
turn tail are protected by typed business logic.

Transcript and tool evidence belonging to a current `Deleting` identity is
protected until that retirement finishes. Reports count these rows under
`identity_deleting`; a stalled retirement can therefore delay reclamation.
After the identity becomes `Deleted`, the usual age, row-floor, and reference
rules apply. This protection does not change audit-event retention or authorize
new evidence writes for a deleting identity.

Online maintenance uses bounded transactions and optional incremental vacuum.
Full `VACUUM` is an explicit offline operation.

Every deleted audit-event prefix also advances a durable scope watermark in
`audit_event_retention_watermarks`. The watermark makes recovery-window reads
independent of the size of retained history.

## Goals

- stop unbounded growth after an operator enables a retention policy;
- never prune canonical current state;
- preserve evidence needed by active lifecycle state;
- preserve pending memory-index outbox sources;
- prune audit streams only as continuous sequence prefixes;
- keep write-lock duration bounded;
- make candidate, protected, deleted, and reclaimed-space results observable;
- support existing databases without export, re-import, or payload backfill.

## Non-goals

- no cross-table SQLite foreign keys;
- no normalization of `payload_json`;
- no generic plugin-style garbage collector;
- no automatic full `VACUUM`;
- no retention for other evidence tables in this change;
- no filesystem lifecycle cleanup.

## Configuration

The persisted surface is:

```toml
[runtime.retention]
enabled = false
audit_events_days = 30
transcript_entries_days = 90
tool_executions_days = 90
audit_events_min_rows_per_scope = 4096
transcript_entries_min_rows = 20000
tool_executions_min_rows = 15000
usage_attempts_days = 400
usage_attempts_min_rows = 20000
interval_hours = 6
incremental_vacuum_pages = 256
```

`enabled` defaults to `false` (opt-in). All other values have
validated defaults. Age and count
values are positive. The audit floor cannot be lower than the HTTP event
replay window.

`usage_attempts_days` defaults to 400 so the usage ledger can cover
year-over-year comparison; it is independent of the trace retention window and
of trace sampling.

The age and count conditions are conjunctive. A table or audit scope at or
below its floor is skipped even when old rows exist. A maintenance pass must
not delete below the floor.

## Evidence Reference Contract

Retention distinguishes strong roots from soft historical references.

Strong roots are:

- incomplete turns and the most recent 64 completed turns for each agent;
- open WorkItems;
- queued, running, or cancelling Tasks;
- active waits and queued or interrupted messages;
- `WorkItemRef.status == active` runtime source refs;
- `ContextEpisodeRecord.source_refs`;
- every unconsumed `runtime_index_outbox` source;
- transcript and tool evidence of a current Deleting identity, until retirement
  completes;
- the configured table and audit-scope row floors.

The collector reads typed records and normalized evidence columns. It must not
use substring matching against JSON.

Old completed `TurnRecord.tool_execution_ids` and resolved, stale, or archived
WorkItem refs are soft references. After retention, their target may resolve
as missing. This is an intentional historical-boundary contract, not
referential corruption.

## Table Rules

### Audit events

Agent scopes and the host scope are planned independently. The first retained
sequence is the earlier of:

- the first sequence whose timestamp is inside the age window;
- the first sequence in the configured newest-row floor.

Only rows before that sequence may be deleted. Timestamp disorder therefore
widens retention rather than creating a sequence hole. `runtime_sequences`
and `event_log_epoch` are not modified.

When one bounded transaction deletes through sequence `D`, that same
transaction advances the scope's `oldest_retained_seq` to at least `D + 1`.
The value never moves backwards and remains present when the retained suffix
is empty. A missing watermark row reads as `0`, meaning no retained prefix is
known to have been deleted; it does not mean the scope has events. Agent
scopes use `agent:<agent_id>` and the host scope uses `host`, matching
`runtime_sequences`.

The schema migration creates no rows and does not infer deletion from gaps in
existing history. After migration, roster, projection, and cursor-error
recovery windows read the current head from
`runtime_sequences.last_value` and the hard recovery floor from the watermark;
they do not aggregate retained `audit_events`. A cursor below a positive floor
continues to use the authoritative `cursor_not_found` recovery contract.

### Transcript and tool evidence

Rows must be older than the age cutoff, outside the global table floor, and
unreferenced by the strong-root set. Candidate discovery is deterministic and
oldest-first. Each transaction deletes at most a fixed internal batch.

The planner protects evidence of current Deleting identities in the same
database view used for candidate selection and deletion, with protection reason
`identity_deleting`. This preserves unfinished retirement and recovery
responsibilities without granting those identities new execution or write
authority. A stalled retirement delays reclamation; once the identity becomes
Deleted, the normal age, floor, and strong-root checks apply.

Surviving `TranscriptEntryKind::ToolResults` (`RefsWithWrapper`) references to
`tool_executions` are tracked in an exact relation table
(`transcript_tool_result_refs`, maintained on `INSERT` / `UPDATE` / `DELETE` of
`transcript_entries`). Existing pre-`v144` databases install the table and
triggers without a startup scan and backfill historical rows incrementally in
bounded retention slices before `tool_executions` pruning unlocks, preserving
exact reference protection across arbitrary timestamps, turns, and agents.

Tool executions are not memory index sources, so deleting one writes no
memory-index delete intent. Legacy index rows of any kind an older runtime
wrote for a tool execution (`tool_command_receipt`, `tool_command_output`,
`tool_execution_output`, and their `*_preview` variants) are hidden from search
and pruned by the next index rebuild, not by retention.

### Operational ledgers and projection revisions

- `input_mutation_receipts` uses `audit_events_days` and
  `audit_events_min_rows_per_scope`, protecting receipts referenced by
  `task_stop_effects`, unfinished `dispatch_memory_checkpoints` /
  `dispatch_memory_retired_handoffs` / open `turn_records`, or `Deleting`
  identities, and deletes any matching `dispatch_memory_auto_commands` row in
  the same transaction.
- `model_requests` uses `tool_executions_days` and `tool_executions_min_rows`
  with the same `identity_deleting` and strong-root protections.
- `conversation_source_revisions` uses `transcript_entries_days` and
  `transcript_entries_min_rows`, pruning only rows whose backing canonical
  evidence row is already absent while keeping one newest witness row per
  surviving turn so `DetailCoverageReason::RetentionGap` stays observable.
- `queue_entries` uses `audit_events_days` and `audit_events_min_rows_per_scope`
  and considers only `status IN ('processed', 'aborted', 'dropped')` (never
  `queued`, `dequeued`, `interrupted`, `interjected`, `quarantined`, or
  `withdrawn`), recording `current_read_prune_tombstones` before deletion when
  `identity_incarnation` is set.

## Online Maintenance

The daemon owns at most one maintenance loop. The loop:

1. reads the latest effective config;
2. does nothing while retention is disabled;
3. plans and executes one bounded pass (capping both per-table scan budgets and
   per-pass delete batches with rotating in-memory cursors so large backlogs or
   protected prefixes never stall the single-writer queue);
4. optionally runs `PRAGMA incremental_vacuum(N)` only when the database is
   already in incremental auto-vacuum mode;
5. schedules a short catch-up backoff (`5s`) while remaining expired backlog is
   draining, and otherwise waits for the configured interval or shutdown.

Failures are logged and retried only on a later scheduled round. They do not
make the runtime unhealthy and do not trigger a tight retry loop.

New empty runtime databases select incremental auto-vacuum before schema
creation. Existing databases are not silently rewritten.

## Offline Compaction

`holon debug runtime-db compact` is an explicit offline command. It acquires a
daemon-held maintenance lock non-blockingly, reports pre-operation page and
freelist statistics, sets incremental auto-vacuum, and runs full `VACUUM`.

The command fails closed while the daemon holds the maintenance lock. It does
not delete or replace the original database file itself; SQLite owns the
atomic rewrite behavior.

## Observability

The dry-run and execution paths share a typed report containing:

- effective policy and cutoffs;
- observed, candidate, protected, and deleted rows by table;
- audit-scope skip counts;
- durable event heads and retention floors on observer recovery surfaces;
- page size, page count, freelist pages, and estimated reclaimable bytes;
- incremental-vacuum result;
- elapsed time.

Structured logs use the same report fields. Maintenance does not add an
unbounded history table.

## Compatibility

No existing business table is rebuilt or backfilled. Existing JSON, HTTP, and
tool response schemas are unchanged. Missing historical evidence remains an
explicit supported result on existing lookup surfaces.
