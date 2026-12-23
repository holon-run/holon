---
title: "RFC: Versioned Key-Value Evidence Cache and Decoupled Control Residency"
date: 2026-12-22
status: draft
handle: rfc-versioned-kv-context-cache
---

# RFC: Versioned Key-Value Evidence Cache and Decoupled Control Residency

## Summary

Holon currently accelerates loaded-agent context assembly and scheduling by
maintaining six coupled, closed-world in-memory domains on `AgentSnapshot`
(`ResidentInputEvidence`, `ResidentWorkDomain`, `ResidentTaskDomain`,
`ResidentSchedulingDomain`, `ResidentEpisodes`, and `CommittedCurrentWrites`),
enforced by `NeedsPreparation` gates on reads and synchronous multi-domain
finalizers inside the single global SQLite writer transaction.

Even after `v133`–`v134` (`#5015`) retired persistent SQLite shadow tables and
`#5761` batched `prepare_input_records_tx` reads, missing even a single key,
cursor, or window slot during `OwnerChange` or `ValidatedRecovery` still
discards the entire `ResidentInputEvidence` map and re-reads, re-projects,
re-decodes, and re-hashes thousands of unchanged historical rows from SQLite
(`32,730` `db.input.prepare.records` passes in ~2 hours on a `102.6 GiB`
production database).

This RFC defines a staged convergence toward version-addressed Key-Value body
caching, **strictly gating implementation so only Phase 1 is approved for
immediate execution**:

- **Approved Scope — Phase 1 (Loader-Internal `VersionedEvidenceCache`, Zero DB Schema Changes)**:
  Introduce a non-authoritative, rebuildable, version-addressed body cache
  inside the existing `InputEvidence` read-preparation loader
  (`crates/holon-runtime/src/runtime_db/input_evidence_snapshot.rs`).
  **Phase 1 does NOT modify `AgentSnapshot`, does NOT remove
  `NeedsPreparation`, does NOT alter writer transitions
  (`transitions/prepared_input.rs`), and introduces ZERO SQLite schema or index
  migrations.**
- **Proposed Future Scope — Phase 2 (Gated on Phase 1 Production Data & Separate DB Migration Sign-Off)**:
  Evaluate replacing `ResidentInputEvidence` with `CachedContextInputs` backed
  by explicit Tier-2 selectors and separately benchmarked covering indexes.
- **Deferred to Separate RFC — Out-of-Turn Writer Preflight & Finalizer Retirement**:
  Moving multi-row preflight checks out of `RuntimeDbWriteQueue::wait_turn()` or
  changing writer finalizers requires a per-transition OCC, in-writer
  re-verification, retry, and replay-idempotency safety matrix and is explicitly
  **out of scope** for this RFC (see [Out-of-Scope Writer Transition Matrix Requirements](#out-of-scope-writer-transition-matrix-requirements-separate-rfc)).

## Relationship to Existing Contracts

- **Canonical SQLite authority & commit-before-publish**
  ([Runtime Transition Commit Contract](./runtime-transition-commit-contract.md)):
  SQLite canonical tables remain the single source of truth.
  `VersionedEvidenceCache` is strictly a non-authoritative read/decode cache:
  every cache miss or cache failure falls back to SQLite, and post-commit cache
  operations never affect commit certainty or quarantine posture.
- **Snapshot residency & deterministic context projection**
  ([Agent Runtime State and Context Snapshots](./agent-runtime-state-and-context-snapshots.md),
  [Turn-Local Context Compaction](./turn-local-context-compaction.md)):
  In Phase 1, `AgentSnapshot`, `MutationOwner`, `NeedsPreparation`, and
  `ContextSnapshot -> BuiltContext -> ProviderInput` remain unchanged.
- **Non-activating cold reads & scoped cancellation**
  ([Runtime Host Activation Admission And Read Projections](./runtime-host-activation-admission-and-read-projections.md),
  [Scoped Runtime DB Reads](./scoped-runtime-db-reads.md)):
  Unloaded-agent reads remain non-activating; reader-pool checkouts keep
  `PRAGMA query_only = ON` and honor `RuntimeDbReadScope` cancellation.
- **Privacy & space reclamation**
  ([Conversation Turn Deletion](./conversation-turn-deletion.md),
  [Runtime SQLite Retention And Space Reclamation](./runtime-db-retention.md)):
  Retention pruning, turn content redaction/deletion, and agent deletion advance
  monotonic eviction generations and immediately purge cached bodies so deleted
  content is neither retained in the cache nor resurrected by concurrent readers.

## Entity Selector & Body Version Mapping

`input_evidence_revision` **cannot** be treated as a universal body-version
column across runtime entities—even within the eight `InputEvidence` families,
`Turn` payloads can change through `conversation_turn_revisions` (e.g., partial
turn content redaction or storage-level turn settlement), and `Message` turn
assignments live in `conversation_input_assignments` outside the immutable
message payload. Outside `InputEvidence`, `WorkItem`, `Task`, and
`ContextEpisode` use distinct ownership and publication schemas.

Every cacheable entity family must separate **(a) its membership/window selector
authority** (always evaluated against SQLite in the caller's coherent read
transaction) from **(b) its exact body version token** (which uniquely determines
the immutable decoded payload bytes):

### 1. Phase 1 Families (`InputEvidence` Loader)

| Family & Canonical Table(s) | Coherent Selector & Relation Authority (Always Read Live from `tx`) | Exact Body Version Token (Cache Key Component) | Notes & Uncached Boundaries |
| --- | --- | --- | --- |
| **`Message`**<br>`messages` + `conversation_input_assignments` | `(agent_id, identity_incarnation)` + `input_evidence_prune_tombstones` exclusion; `related_turn_id` queried live from `conversation_input_assignments(agent_id, message_id)` | `(input_evidence_revision, content_hash)`<br>*(Rows with `content_hash IS NULL` bypass cache or include `payload_bytes` + verified digest)* | `MessageEnvelope` body is append-only; `conversation_input_assignments.turn_id` can be bound after message birth (`rev = 1`), so `related_turn_id` and `present_input_turn_on` are **never** frozen in the cached body. |
| **`Transcript`**<br>`transcript_entries` | `(agent_id, identity_incarnation)`, `turn_id` / `transcript_seq`, `input_evidence_prune_tombstones` exclusion | `(input_evidence_revision, content_hash)`<br>*(Legacy `content_hash IS NULL` rows bypass cache)* | Append-only; turn deletion or retention physically deletes the row and records a prune tombstone (`conversation_source_revisions` tracks conversation-read-model deltas). |
| **`ToolExecution`**<br>`tool_executions` | `(agent_id, identity_incarnation)`, `created_at` / `evidence_id`, `input_evidence_prune_tombstones` exclusion | `(input_evidence_revision, content_hash)` | Caches **only** bounded `ToolContextProjection` (`< 4 KiB`), never raw `payload_json`. `Pending -> terminal` updates both `input_evidence_revision` and `content_hash`. `RunOnce` product loans still read `qualified_tool_body_on` directly from SQLite. |
| **`Brief`**<br>`briefs` | `(agent_id, identity_incarnation)`, `created_at` / `evidence_id`, `input_evidence_prune_tombstones` exclusion | `(input_evidence_revision, COALESCE(created_event_seq, 0), content_hash)` | Captures both `InputEvidence` revision and event-ledger sequence marker (`revision_marker`). |
| **`Turn`**<br>`turn_records` `LEFT JOIN` `conversation_turn_revisions` | `(agent_id, identity_incarnation)`, `turn_index` / `(owner_kind, owner_id)` / `created_at`, `input_evidence_prune_tombstones` exclusion *(full turn erasure clears `identity_incarnation = NULL, input_evidence_revision = NULL`)* | `(input_evidence_revision, COALESCE(summary_revision, 0), COALESCE(detail_revision, 0), COALESCE(result_settled, 0), terminal_kind, completed_at, content_deleted_at)` | **Critical**: Partial `delete_turn_content` redaction and `upsert_turn_record_tx` mutate `turn_records.payload_json` and `content_deleted_at` while bumping `conversation_turn_revisions.{summary_revision, detail_revision}`. All components must be part of the Turn cache version token. |
| **`Attempt`**<br>`execution_protocol_attempts` | `(agent_id, identity_incarnation)`, `lifecycle_state` / `source_message_id`, `input_evidence_prune_tombstones` exclusion | `(input_evidence_revision, lifecycle_state, source_generation, COALESCE(terminal_outcome_id, ''), COALESCE(recovery_of_attempt_id, ''))` | Decoded `ExecutionAttempt` body is cached, but `attempt_turn::for_load(tx, scope, binding, attempt)` **must still run on `tx`** because turn-attachment proof depends on live `turn_records` / `turn_activation_attachments` state. |
| **`Outcome`**<br>`execution_protocol_outcomes` | `(agent_id, identity_incarnation)`, `outcome_id`, `input_evidence_prune_tombstones` exclusion | `(input_evidence_revision, attempt_id)` | Write-once terminal execution outcome record. |
| **`WorkExecution`**<br>`execution_protocol_work_items` | `(agent_id, identity_incarnation)`, `lifecycle_state`, `input_evidence_prune_tombstones` exclusion | **Uncached in Phase 1** *(or `(input_evidence_revision, source_revision, generation, lifecycle_state)` only when non-legacy)* | `project_legacy_in_flight_work_item` inspects live open `execution_protocol_attempts` for pre-migration `in_flight` rows, and active work-execution row counts per agent are tiny (~0–5), so bypassing cache in Phase 1 preserves 100% legacy projection fidelity at negligible cost. |

### 2. Future Phase 2 Domain Mapping (Not Cached in Phase 1)

If Phase 2 later extends body caching beyond `InputEvidence`, it must use each
domain's native publication revision and respect remaining body-dependent
selectors:

| Entity & Canonical Table(s) | Tier-2 Coherent Selector Authority & Remaining Body-Read Boundaries | Native Body Version Token |
| --- | --- | --- |
| **`WorkItem` / `WaitCondition` / `WorkItemContinuation`**<br>`work_items`, `wait_conditions`, `work_item_continuations`, `work_domain_current`, `work_prune_tombstones` | Scoped by `(agent_id, identity_incarnation)` and `work_domain_current.revision` (plus `episode_continuity_seeds` manifests for `legacy_adopted` scopes).<br>• Live WorkItems: `work_items.state IN ('open', 'completing')`<br>• History window: `work_items.state != 'open'` (`LIMIT nonopen_limit + 1`, `<= WORK_NONOPEN_WINDOW`)<br>• Unresolved waits: `wait_conditions.status IN ('active', 'triggered')`<br>• Active frames: `work_item_continuations.state = 'active'`<br>• Mandatory roots: `AgentState.current_work_item_id`, `current_execution_binding.work_item_id`.<br>**Body-read boundary**: Wait-relation closure (`load_wait_relations_tx`) and `$.work_refs` status inspection read JSON fields not fully projected to scalar columns, requiring either a revision-verified cached body or SQLite body read. | **`work_publication_revision`**<br>(paired with `work_items.revision` on `WorkItem` and `updated_at` / `status` on `WaitCondition`) |
| **`Task` / `TaskResultSettlement`**<br>`tasks`, `task_result_settlements`, `task_domain_current`, `task_prune_tombstones` | Scoped by `(owner_agent_id, identity_incarnation)` and `task_domain_current.revision`.<br>• Active tasks: `tasks.status IN ('queued', 'running', 'cancelling')`<br>• Terminal window: `tasks.status IN ('completed', 'failed', 'cancelled')` (`LIMIT terminal_limit`, `<= TASK_TERMINAL_WINDOW`)<br>• Unsettled deliveries: `task_result_settlements.state != 'settled'`<br>• Mandatory roots: pending `TaskResult` queue sources and WorkItem task references.<br>**Dynamic non-cacheable boundary**: Running child-agent / background-process status headers (`status_observation` / `sync_child_observers_tx`) observe live child state and **cannot** be served from a static task body cache. | **`task_publication_revision`** |
| **`ContextEpisode`**<br>`context_episode_anchors`, `episode_memory_results`, `agent_episode_continuity`, `episode_continuity_members` | `context_episode_anchors` has **no** `identity_incarnation` or revision column on the table.<br>Selector must resolve `agent_episode_continuity(agent_id, identity_incarnation, policy_version)` (`fresh_empty` vs `legacy_adopted(seed_id)`), then select `episode_id`s from `context_episode_anchors e` where `EXISTS (episode_memory_results r WHERE r.agent_id=?1 AND r.identity_incarnation=?2 AND r.phase_version='post_dispatch_memory/v1' AND r.finalized_episode_id=e.episode_id)` OR `EXISTS (episode_continuity_members m WHERE m.seed_id=?4 AND m.episode_id=e.episode_id)`, ordered by `e.ended_at DESC, e.started_at DESC, e.episode_id ASC LIMIT recent_limit + 1`, plus `AgentState.working_memory.active_episode_builder` collision check. | Write-once immutable payload (`validate_immutable_episode_upsert_tx`), keyed by `(agent_id, identity_incarnation, episode_id)` + `episode_continuity_members.content_digest` (when legacy-adopted). Invalidated covering episodes are physically `DELETE`d by `delete_turn_content`. |

## Phase 1 Design: Non-Authoritative `VersionedEvidenceCache` in Loader

### 1. Non-Authoritative & Fault-Isolated Contract

`VersionedEvidenceCache` is an internal, rebuildable acceleration structure owned
by `RuntimeDb`:

1. **SQLite fallback on every miss or fault**: Any cache miss, oversized entry
   bypass, zero-capacity configuration, or internal fault falls back immediately
   to loading and decoding canonical SQLite rows on the caller's existing
   `rusqlite::Transaction`.
2. **Strict uncommitted-transaction isolation**:
   `prepare_input_records_tx` consults and populates `VersionedEvidenceCache`
   **only** when executing on a read-only connection (`PRAGMA query_only = 1`,
   which is enforced on all `preparation_readers` and `readers` pool
   connections). Calls running inside a read-write writer transaction
   (`PRAGMA query_only = 0`, including startup recovery mutations and
   `SAVEPOINT` rollback probes) bypass the cache completely so uncommitted or
   rolled-back data can **never** enter `VersionedEvidenceCache`.
3. **Post-commit write-through & eviction cannot fail transitions**:
   If optional post-commit write-through is invoked after `tx.commit()` succeeds,
   any cache error or admission rejection is swallowed after incrementing
   diagnostic counters (`cache.evidence.write_failures` /
   `cache.evidence.bypassed_oversized`). A cache failure **must never** return an
   `Err` from a committed writer transition, trigger `MutationOwner`
   reconciliation, or place an agent into `quarantine` or `unknown` commit
   certainty.
4. **Cold restart rebuildability**: Process restart or reopening `RuntimeDb`
   starts with an empty `VersionedEvidenceCache` and reconstructs identical
   `ResidentInputEvidence` snapshots from SQLite.

### 2. Deletion, Retention, Generation Tombstones & `Arc` Lifecycle

Deleting or pruning durable evidence requires clear guarantees across four
layers:

```mermaid
sequenceDiagram
    participant R as Concurrent Prep Reader (query_only=1)
    participant C as VersionedEvidenceCache
    participant W as Deletion / Retention Writer

    R->>C: 1. Capture read_gen = C.generation() (while autocommit=true, BEFORE BEGIN)
    R->>R: 2. BEGIN DEFERRED & pin SQLite WAL snapshot; miss on (agent, inc, family, id, ver)
    W->>W: 3. COMMIT delete_turn_content / retention / agent_delete in SQLite
    W->>C: 4. evict_records / evict_scope -> bump generation & record tombstone_gen
    R->>C: 5. put_if_uninvalidated(key, value, read_gen)
    Note over C: tombstone_gen > read_gen -> DROP stale insert!
```

1. **Anti-resurrection generation fencing**:
   - `VersionedEvidenceCache` maintains a global monotonic
     `generation: AtomicU64` plus bounded per-agent, per-scope
     (`(agent_id, identity_incarnation)`), and per-record
     (`(agent_id, family, record_id)`) invalidation watermarks
     (`invalidated_at_gen`) inside each shard.
   - A reader captures `read_gen = cache.current_generation()` **strictly before
     opening its SQLite transaction** (`connection.is_autocommit() == true`,
     prior to `BEGIN DEFERRED` and before SQLite can pin any WAL read-mark on
     that connection), enforcing `R_gen < R_snapshot < W_commit < W_evict`.
     Capturing `read_gen` inside a batch loader after the transaction snapshot is
     already open is forbidden. When inserting a decoded record on miss, the
     shard rejects the insertion if `global_clear_gen > read_gen`,
     `floor_gen > read_gen`, `agent_invalidated_gen > read_gen`,
     `scope_invalidated_gen > read_gen`, or `record_invalidated_gen > read_gen`.
   - Thus an in-flight reader holding an older WAL snapshot across a concurrent
     `delete_turn_content`, retention pass, or agent deletion **cannot**
     re-populate the cache with deleted content.
2. **Explicit eviction hooks**:
   - **Retention pruning** (`retention.rs` / `publish_pruned_input_evidence_tx`
     after transaction commit): Calls
     `cache.evict_keys(scope, removed_keys)` to purge all versions of the pruned
     `(agent_id, incarnation, family, record_id)` entries and record their
     invalidation generation.
   - **Turn content deletion** (`turn_content_deletion::delete_turn_content`
     after transaction commit): Calls `cache.evict_keys` for the target `Turn`
     and all `removed_evidence` IDs (or `cache.evict_agent(&agent_id)` when
     simpler/broader), immediately dropping pre-redaction `Turn` and child
     evidence bodies from the cache.
   - **Agent deletion / incarnation retirement**: Calls
     `cache.evict_agent(&agent_id)` on deletion commit, purging every cached
     entry across all incarnations of `agent_id`.
3. **Eviction failure degradation**:
   -Shard locks use non-panicking recovery (`Mutex::lock().unwrap_or_else(|e| e.into_inner())`
   or full shard reset) and an atomic `global_clear_gen` fallback: if targeted
   eviction ever fails to inspect a shard cleanly, `cache.clear_all()` bumps
   `global_clear_gen` and replaces shard maps with empty allocations so deleted
   bodies are unconditionally dropped.
4. **In-flight `Arc` and already-captured `ContextSnapshot` boundary**:
   - Eviction guarantees **zero remaining `Arc` references inside
     `VersionedEvidenceCache`** immediately upon completion.
   - **Resident `AgentSnapshot`**: Retention and turn-deletion writers already
     coordinate with `MutationOwner` / domain invalidation so subsequent
     captures observe the post-deletion root.
   - **Already-captured in-flight `ContextSnapshot`**: `ContextSnapshot` is an
     immutable value owned by a single active provider turn task. Note that
     `delete_turn_content` (`turn_content_deletion.rs`) already rejects deleting
     an actively executing turn at the SQLite admission gate, and agent
     force-delete triggers `current_run_abort` to cancel in-flight provider
     turns. Any `Arc` held by a concurrent read-only turn execution lives at
     most until that single turn attempt settles or aborts and is never written
     back to `VersionedEvidenceCache` or `AgentSnapshot`.

### 3. Two-Step Batched Loader Integration in `prepare_input_records_tx`

Within `prefetch_family_batch_tx` (`input_evidence_snapshot.rs`, chunk size up to
`256` keys, plus a byte lookahead bound on miss fetches):

1. **Step 1 — Batched Tombstone & Lightweight Header/Version Query**:
   - Query `input_evidence_prune_tombstones` for the chunk (`IN (...)`).
   - Query only the lightweight metadata & version columns for live IDs in the
     chunk (**omitting `r.payload_json` and omitting SQLite `tool_projection`
     JSON extraction**):
     - For `Turn`: `LEFT JOIN conversation_turn_revisions rev ON rev.agent_id = r.agent_id AND rev.turn_id = r.turn_id` to fetch `(input_evidence_revision, summary_revision, detail_revision, result_settled, terminal_kind, completed_at, content_deleted_at)`.
     - For `Message`: fetch `(content_hash, message_seq, created_at, related_turn_id, input_evidence_revision)`.
     - For `Transcript`, `ToolExecution`, `Brief`, `Attempt`, `Outcome`: fetch
       their normalized header columns and version fields from [Entity Selector & Body Version Mapping](#1-phase-1-families-inputevidence-loader).
   - For each row with a valid scoped `input_evidence_revision`, probe
     `VersionedEvidenceCache` with `(scope, family, id, version_token)`.
   - **On cache hit**: Reuse the cached `Arc<CachedInputRecord>` (containing the
     decoded `PreparedInputEvidence` / `CanonicalInputEvidence`, verified
     `content_digest`, and `resident_bytes`), combine it with live relational
     observations (`Message.related_turn_id`, `Attempt` `attempt_turn::for_load`),
     and record attribution counters.
2. **Step 2 — Batched Payload / Tool-Projection Query for Cache Misses Only**:
   - Collect only the subset of IDs that missed `VersionedEvidenceCache`.
   - If the miss list is empty, **zero `payload_json` strings are copied into
     Rust, zero SQLite `tool_projection` JSON extractions run, zero
     `serde_json::from_str` decodes run, and zero SHA-256 digests are
     computed**.
   - For misses only, fetch `r.payload_json` (in byte-bounded sub-batches) or
     `tool_projection_json_expr()` (for `ToolExecution`), run the exact existing
     digest verification and canonical decode, and call
     `cache.put_if_uninvalidated(key, entry, read_gen)`.

### 4. Cache Structure, Capacity Targets & Cross-Agent Eviction

- **Sharded concurrent LRU**: `64` shards protected by lightweight synchronous
  mutexes, avoiding global lock contention across the 4-slot preparation pool
  and 16-slot ordinary reader pool. (Lookup complexity target is amortized
  constant-time per key, to be verified under concurrent reader benchmarks.)
- **Memory budget (configurable target, pending benchmark tuning)**:
  - Expose `HOLON_EVIDENCE_CACHE_BYTES` / runtime configuration with an initial
    conservative default target (e.g., `64 MiB`–`128 MiB` initial default for
    Phase 1, single-entry cap `1 MiB` so anomalous large messages bypass the
    cache rather than evicting thousands of small records; setting `0` disables
    caching cleanly).
  - Final desktop (macOS menu app) versus multi-agent server defaults—and
    whether per-agent byte-share caps or segmented W-TinyLFU admission are
    needed to prevent one noisy high-volume agent (e.g., `holon-reviewer`) from
    evicting smaller interactive agents—will be determined by multi-agent
    workload benchmarks before Phase 2.

## Database Schema & Index Discussion (No DB Changes in Phase 1)

**Phase 1 introduces zero database schema changes, zero new indexes, and zero
migrations.**

### Physical SQLite Record-Layout Finding for Future Phase 2 Evaluation

Inspection of `crates/holon-storage/src/migrations.rs` and `schema.rs` reveals
an important physical detail in SQLite's record format:

- `messages`, `transcript_entries`, `tool_executions`, `briefs`, and
  `turn_records` were originally created with `payload_json TEXT NOT NULL` as
  their last column, and `v130` appended `identity_incarnation`,
  `input_evidence_revision`, and `input_evidence_birth_seq` **after**
  `payload_json` via `ALTER TABLE ... ADD COLUMN`.
- Because SQLite chains overflow pages as a singly-linked list, reading
  `input_evidence_revision` from the table heap on a row whose `payload_json`
  spills across overflow pages (> ~2–4 KiB, most notably `tool_executions` with
  multi-megabyte raw outputs) still requires SQLite to traverse that row's
  overflow-page pointers even when `payload_json` itself is not projected into
  Rust.
- For rows that fit on a single 4 KiB B-tree leaf page (typical messages, turns,
  briefs, and short transcript entries), Phase 1 already avoids overflow IO in
  addition to eliminating SQLite JSON extraction, Rust JSON deserialization, and
  SHA-256 hashing.

### Candidate Phase 2 Index Changes (For Discussion & Separate Migration Gate Only)

If post-Phase-1 profiling on a `~100 GiB` database shows that overflow-chain
traversal on oversized `tool_executions` / `transcript_entries` headers remains
a dominant IO cost, a **separate, dedicated database migration PR** may evaluate
adding targeted covering indexes (without generated columns unless profiling
proves otherwise):

1. `tool_executions(agent_id, evidence_id, identity_incarnation, input_evidence_revision, content_hash, created_at) WHERE identity_incarnation IS NOT NULL`
   *(Allows Step-1 cache-version lookups on multi-MB tool rows to be 100%
   index-only, never touching table heap or overflow pages on cache hits.)*
2. `transcript_entries(agent_id, evidence_id, identity_incarnation, input_evidence_revision, content_hash, transcript_seq, created_at, turn_id) WHERE identity_incarnation IS NOT NULL`
3. Window covering extensions on `turn_records`, `briefs`, `tool_executions`,
   and `transcript_entries` if Phase 2 `CachedContextInputs` is pursued
   (targeting sub-millisecond selector cuts, to be validated by benchmark rather
   than assumed as `< 0.5 ms` guarantees).
4. **No generated columns by default**: `TrustedOperator` window filtering
   already bounds scans via `idx_messages_agent_trusted_operator` / sequence
   predicates (`#5296`); no generated column will be added unless production
   profiling proves an index gap.

### Mandatory Standalone Acceptance Gate for Any Future DB Migration

No covering-index migration may be bundled into cache logic changes. Any future
index migration must pass a standalone verification gate:

- `EXPLAIN QUERY PLAN` proof confirming `USING COVERING INDEX` (no table heap or
  temp B-tree fallback);
- Measured `CREATE INDEX` wall-clock build time, temporary disk space peak, and
  exclusive startup migration lock impact on a `~100 GiB` production-scale
  SQLite snapshot;
- Transactional failure rollback test and pre-upgrade backup verification
  (`SCHEMA_UPGRADE_BACKUP_LABEL`);
- Backward-compatibility check ensuring older read queries and rollback paths
  remain unaffected.

## Out-of-Scope Writer Transition Matrix Requirements (Separate RFC)

Moving multi-row preflight reads out of `RuntimeDbWriteQueue::wait_turn()` or
retiring `queue_finalize` in `transitions/prepared_input.rs` (formerly sketched
as "Phase 3") **cannot** be treated as a uniform mechanical refactor and will be
specified in a separate RFC. That RFC must supply a per-transition matrix
covering every command family (`queue_admit`, `queue_settle`, `work_item_*`,
`wait_*`, `task_*`, `tool_execution`, `tool_result`, `turn_content_deletion`):

| Required Column | Question the Separate Writer RFC Must Answer Per Transition |
| --- | --- |
| **Out-of-turn reader preflight** | Which multi-row reads are safe to evaluate on an optimistic `DEFERRED` reader snapshot before `wait_turn()`? |
| **Exact OCC fence vector** | Which exact `(incarnation, control_revision, work_publication_revision, task_publication_revision, queue_status, ...)` integers fence the preflight observation? |
| **Mandatory in-writer point re-verification** | Which invariants **must** still be checked after `BEGIN IMMEDIATE` inside the writer turn (e.g., active claim mutual exclusion, sequence allocation, cross-table uniqueness, deletion barriers)? |
| **Conflict retry & backoff** | How many times does `CanonicalChanged` retry out-of-turn preflight before surfacing a typed conflict, and what bounds tail latency under contention? |
| **Replay & idempotency (`audit` / `outbox`)** | How do `InputMutationReceipt` / `command_nonce` / expected-revision checks guarantee that retries or uncertain commits never emit duplicate `audit_events` or `runtime_index_outbox` rows? |

## Phase 1 Acceptance Criteria

Phase 1 implementation is complete only when all six verification gates pass:

1. **Hit/miss behavioral equivalence**:
   Cold-cache (100% miss), warm-cache (100% hit), and mixed partial-hit runs of
   `prepare_input_evidence_*` / `load_input_evidence_*` produce bit-identical
   `ResidentInputEvidence` records, `EvidenceLocator` revisions and digests,
   window coverages, `unavailable` sets, `message_turn_keys` (including newly
   assigned turns on previously cached messages!), and error outcomes.
2. **Version / revision mismatch fallback to SQLite**:
   Advancing `input_evidence_revision`, bumping `conversation_turn_revisions`
   (`summary_revision` / `detail_revision` / `result_settled` or
   `content_deleted_at`), or changing `content_hash` / `Attempt` lifecycle
   markers deterministically misses the stale cache entry and loads the updated
   canonical payload from SQLite.
3. **Zero residual bodies after retention, turn deletion, or agent deletion**:
   - `publish_pruned_input_evidence_tx` / online retention evicts pruned keys;
   - `delete_turn_content` evicts redacted/erased turn and child evidence keys;
   - agent deletion evicts all entries for `agent_id`;
   - anti-resurrection generation fencing prevents a simulated concurrent
     pre-deletion reader from inserting stale deleted bodies back into the
     cache.
4. **Cache failure isolation**:
   Simulated cache write failures, disabled/zero-byte cache configuration,
   oversized-entry rejection, or shard-reset degradation cleanly fall back to
   SQLite on reads and never cause a committed writer transition to fail or
   enter `quarantine` / `unknown` recovery state.
5. **Cold restart rebuildability**:
   Dropping and reopening `RuntimeDb` (fresh empty `VersionedEvidenceCache`)
   rebuilds identical `ResidentInputEvidence` state purely from SQLite.
6. **Focused benchmark demonstrating CPU/IO improvement**:
   A reproducible benchmark over a multi-hundred-record mixed fixture (including
   large `ToolExecution` payloads and `Transcript` turns) measuring cold vs
   repeated `OwnerChange` preparation (`prepare_input_records_tx`) reports
   wall-clock latency, SQLite payload/projection query counts, and canonical
   JSON decode / SHA-256 hash counts (`INPUT_PREPARE_*` attribution).
