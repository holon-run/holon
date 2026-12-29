---
title: "RFC: Versioned Key-Value Evidence Cache and Decoupled Control Residency"
date: 2026-12-22
status: accepted
handle: rfc-versioned-kv-context-cache
issue:
  - 6049
---

# RFC: Versioned Key-Value Evidence Cache and Decoupled Control Residency

## Summary

Holon originally accelerated loaded-agent context assembly and scheduling by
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

Post-Phase-1 production observation (`9.06h` across 85+ agents) proved that
`VersionedEvidenceCache` achieved `1.162M` hits (`87.8%`) and reduced total
canonical JSON decode + SHA-256 verification across all misses to `7.4 s` total,
while closed-world `ResidentInputEvidence` remained responsible for `20,282`
`db.input.prepare.records` passes (`2,471.6 s` cumulative read time), `1,149`
`CoverageMiss` invalidations on external queue appends, `442` full-domain
`ValidatedRecovery` reloads, scheduler claim blocking at `MutationOwner`, and
per-agent `BTreeMap` duplication.

This RFC defines the two-phase convergence onto version-addressed Key-Value body
caching for `InputEvidence`:

- **Delivered — Phase 1 (Loader-Internal `VersionedEvidenceCache`, Zero DB Schema Changes)**:
  Introduced a non-authoritative, rebuildable, version-addressed body cache
  inside `InputEvidence` read preparation (`crates/holon-runtime/src/runtime_db/evidence_cache.rs`
  and `input_evidence_snapshot.rs`) with 64-shard concurrent LRU eviction and
  pre-`BEGIN` `read_gen` anti-resurrection fencing.
- **Delivered — Phase 2 (`#6049`, 7-Stage Convergence to Single-Layer `InputEvidence` Reads)**:
  Retired closed-world `AgentSnapshot.input_evidence` (`ResidentInputEvidence`)
  through a gated **7-stage whole-request rollout** onto one short `DEFERRED`
  SQLite selector cut on the isolated `preparation` reader pool +
  incarnation-scoped `CachedScopedEvidenceReader` backed by
  `VersionedEvidenceCache`.
  - **Strict domain decoupling**: Phase 2 retired **only**
    `AgentSnapshot.input_evidence` (`ResidentInputEvidence`), replacing it on
    `AgentSnapshot` with lightweight `SchedulerObserverFacts` (`<= 17`
    `BriefRecord`s + canonical `WorkItemExecutionRecord` states for zero-SQL
    loaded observer projections); `work`, `tasks`, `scheduling`, and `episodes`
    remain resident on `AgentSnapshot` and are not coupled into this rollout.
  - **Strict DDL isolation**: Any covering-index migration (Stage 2B,
    `tool_executions` header covering index) is strictly isolated in a
    standalone migration PR and never bundled with reader code or capacity
    tuning.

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
  `ContextSnapshot -> BuiltContext -> ProviderInput` remains pure and
  idempotent over an immutable `ContextSnapshot`. Following Phase 2 (`#6049`),
  current control facts (`AgentState`, `work`, `tasks`, `scheduling`,
  `episodes`, and lightweight `SchedulerObserverFacts`) remain resident on
  `AgentSnapshot` while historical `InputEvidence` is acquired via a single
  short `DEFERRED` read cut + `CachedScopedEvidenceReader` fenced against
  `PublicationToken` and cross-domain publication revisions.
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
   `CapturedInputEvidence` / `ContextSnapshot` read cuts purely from SQLite.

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

### 4. Cache Structure, Capacity Targets & Reader Pool Sizing

- **Sharded concurrent LRU**: `64` shards protected by lightweight synchronous
  mutexes, avoiding global lock contention across the isolated `preparation`
  reader pool and 16-slot `ordinary` reader pool.
- **Memory budget (independently configurable & revertible)**:
  - Expose `HOLON_EVIDENCE_CACHE_BYTES` with a host-wide default of **`256 MiB`**
    (`DEFAULT_EVIDENCE_CACHE_BYTES = 256 * 1024 * 1024`, raised from Phase 1's
    initial `128 MiB` baseline in Stage 2A) and a single-entry ceiling of
    `1 MiB` (`DEFAULT_MAX_ENTRY_BYTES`) so anomalous large payloads bypass the
    cache rather than evicting thousands of normal entries. Setting
    `HOLON_EVIDENCE_CACHE_BYTES=0` cleanly disables caching and falls back 100%
    to canonical SQLite reads.
  - Retain the simple 64-shard global LRU without Segmented LRU / W-TinyLFU
    complexity unless multi-agent production telemetry demonstrates cross-agent
    cache thrashing at `256 MiB` (note `ToolExecution` caches only `< 4 KiB`
    `ToolContextProjection` records).
- **Isolated `preparation` reader pool capacity (independently configurable & revertible)**:
  - Keep context/preparation `DEFERRED` read cuts on the dedicated `preparation`
    reader pool (isolated from external HTTP control-plane reads on the 16-slot
    `ordinary` pool) and set `DEFAULT_PREPARATION_MAX_CONNECTIONS = 8` (raised
    from `4` in Stage 2A).
  - Operators can independently tune or revert this limit via
    `runtime.db_readers.preparation_max_connections` without changing code or
    schema. When `preparation_max_connections` is omitted alongside a persisted
    `ordinary_max_connections` in `57..=60`, configuration resolution preserves
    the legacy fallback of `4` so pre-upgrade configurations remain valid within
    the `64`-connection ceiling, while explicit pairs exceeding `64` are still
    rejected.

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

1. `tool_executions(agent_id, evidence_id, identity_incarnation, input_evidence_revision, content_hash, created_at)`
   *(Must be a non-partial index with leading `(agent_id, evidence_id)`: Step-1
   `prefetch_family_batch_cached_tx` queries `WHERE r.agent_id=?1 AND r.evidence_id IN (...)`
   without `WHERE r.identity_incarnation IS NOT NULL` so historical `NULL` or
   foreign-incarnation rows surface `revision = NULL` (`NeedsPreparation`) rather
   than `Missing`. A non-partial index with leading `(agent_id, evidence_id)`
   satisfies `SEARCH r USING COVERING INDEX` on the unchanged production SQL,
   never touching table heap or overflow pages on cache hits.)*
2. `transcript_entries(agent_id, evidence_id, identity_incarnation, input_evidence_revision, content_hash, transcript_seq, created_at, turn_id)`
3. Window covering extensions on `turn_records`, `briefs`, `tool_executions`,
   and `transcript_entries` if Phase 2 `CachedContextInputs` is pursued
   (targeting sub-millisecond selector cuts, to be validated by benchmark rather
   than assumed as `< 0.5 ms` guarantees).
4. **No generated columns by default**: `TrustedOperator` window filtering
   already bounds scans via `idx_messages_agent_trusted_operator` / sequence
   predicates (`#5296`); no generated column will be added unless production
   profiling proves an index gap.

### Mandatory Standalone Acceptance Gate for Any Covering-Index Migration (Stage 2B)

No covering-index DDL migration may ever be bundled with `CachedScopedEvidenceReader`,
capacity tuning, or runtime consumer cutovers.

1. **Candidate isolation**:
   - `tool_executions` header covering index
     (`idx_tool_executions_cache_header` on
     `tool_executions(agent_id, evidence_id, identity_incarnation, input_evidence_revision, content_hash, created_at)`)
     is the **sole** initial Stage 2B migration candidate.
   - `transcript_entries` must be benchmarked separately and never bundled into
     the `tool_executions` migration.
   - Orthogonal selector indexes in `#6039` (`idx_tool_executions_agent_latest`, `v158`)
     and `#6046` (`TrustedOperator` `json_valid` scoped partial index, `v159`) remain
     separate, permanent prerequisites coordinated via `HEAD_SCHEMA_VERSION`.
2. **Required standalone verification evidence**:
   - `EXPLAIN QUERY PLAN` proof on the exact production SQL confirming
     `USING COVERING INDEX` with zero table-heap fallback and zero temporary
     B-tree sort;
   - Cold and warm SQLite page-read measurements plus write-amplification
     benchmarks on `tool_executions` inserts/settlements;
   - Measured `CREATE INDEX` wall-clock build time, temporary disk peak, and
     exclusive startup migration lock duration on an isolated `~100 GiB`
     production-scale SQLite fixture;
   - Transactional failure rollback test, backup-policy decision verification,
     and bidirectional read/write compatibility across older and newer binaries.
3. **No pre-assumed backup waiver**:
   - Declaring `backward_compatible = true` does **not** automatically waive the
     RFC backup gate on `~100 GiB` databases; `verified_backup = false` must not
     be pre-assumed without explicit standalone migration review, measurement,
     and operator authorization.

#### Stage 2B Empirical Verification Record (`v160`: `idx_tool_executions_cache_header`)

Verified on an isolated `100.17 GiB` physical SQLite WAL database (`102,400` ×
`1 MiB` `tool_executions` rows across 64 agents matching the post-`v130`
`ALTER TABLE ADD COLUMN` physical record layout and all 7 pre-`v160` indexes)
plus deterministic `SQLITE_DBSTATUS_CACHE_*` compatibility tests:

- **Query plan on unchanged Step-1 SQL**:
  `SEARCH r USING COVERING INDEX idx_tool_executions_cache_header (agent_id=? AND evidence_id=?)`
  (zero table-heap fallback, zero `TEMP B-TREE`; preserves `NULL` revision
  classification for legacy `NULL` and foreign-incarnation rows).
- **Step-1 header read cost (32 scattered `1 MiB` `ToolExecution` rows across `100.17 GiB`)**:
  - Cold OS physical read (`POSIX_FADV_DONTNEED`): `39.80 MiB` (`41,738,240 B`)
    -> `376.0 KiB` (`385,024 B`, **108.4× I/O reduction**); cold wall latency
    `72.57 ms -> 19.92 ms` (**3.64× faster**).
  - Warm SQLite page-cache latency (`16 MiB` `cache_size`): `15.22 ms -> 0.074 ms`
    (**205.7× faster**).
  - Deterministic unit fixture (`18 × 256 KiB` rows): cold `CACHE_MISS` and warm
    `CACHE_HIT` both drop from `1,030` pages down to `2` index pages.
- **Cold startup `CREATE INDEX` build & lock profile (`100.17 GiB` DB after `POSIX_FADV_DONTNEED`)**:
  - Wall-clock build time: `154.56 s` (one-time overflow-chain scan to extract
    `input_evidence_revision` / `identity_incarnation`);
  - Exclusive writer lock wait: `154.47 s`, while concurrent WAL snapshot
    readers remain unblocked (`concurrent_wal_reader = true`);
  - Temporary sorter disk spill (`SQLITE_TMPDIR` peak): `0.0 MiB`;
  - Net index footprint added to database: `+7.88 MiB` (`0.0077%` of `100.17 GiB`).
- **Write amplification (`1,000` inserts across `7 -> 8` indexes + `TRUNCATE` checkpoint)**:
  `168.59 ms -> 225.96 ms` (`+0.057 ms/row`; `<= +1` dirty index page per insert).
- **Backup gate & bidirectional compatibility**:
  Per explicit operator ruling (2026-12-29) following Stage 3 delivery (`#6069`),
  `v160` is registered in `Migration::backward_compatible()` (`verified_backup = false`)
  to avoid an additional multi-minute `~100 GiB` pre-upgrade file copy and `100 GiB`
  free-disk requirement, backed by automated failure-rollback and `v159 <-> v160`
  bidirectional read/write tests.

## Phase 2 Design: Single-Layer `InputEvidence` Convergence (`#6049`)

Phase 2 retires closed-world `AgentSnapshot.input_evidence` (`ResidentInputEvidence`)
and replaces its 108 runtime call sites with five bounded read patterns over one
short `DEFERRED` SQLite transaction + `CachedScopedEvidenceReader`
(`VersionedEvidenceCache`), while keeping `work`, `tasks`, `scheduling`, and
`episodes` resident on `AgentSnapshot`.

### 1. Consumer Mapping Matrix

| Consumer Class | Representative Modules | Legacy `ResidentInputEvidence` Usage | Phase 2 Single-Layer Replacement (`DEFERRED` Cut + `CachedScopedEvidenceReader`) |
| --- | --- | --- | --- |
| **1. Context Assembly (`ContextInputs`)** | `runtime/context_capture.rs`<br>`context/inputs.rs`<br>`runtime_db/context_inputs.rs` | 6 history windows, per-turn `Transcript` closure, completion `Brief` source closure, admitted `TaskResult` settlement messages | Single short `DEFERRED` read transaction on `preparation_readers`: validate `ContextScopeRead`, `(identity_incarnation, control_revision)`, and depended `work`/`task` revisions; run indexed window/turn selectors + two-step `VersionedEvidenceCache` lookup + live dynamic relation checks; release reader before any `.await` / model / filesystem I/O. |
| **2. Scheduler Anchor Selection & Queue Claim Preflight** | `runtime/scheduler_executor.rs`<br>`runtime/input_consumption/read.rs`<br>`runtime/waiting.rs`<br>`runtime/task_result_routing.rs` | Queue candidate message headers/bodies (`<= 64` scanned, `<= 8` / `24 KiB` admitted), `TaskResultReplayProjection` source checks, live protocol roots (`open_attempt_ids`, `nonterminal_work_item_ids`) | Narrow short `DEFERRED` cut fetching only candidate `message_id IN (...)` headers/bodies via `CachedScopedEvidenceReader` + indexed live protocol keys (zero historical Turn/Transcript window loading). Write transaction re-verifies candidate, priority, queue status, binding, and mutual exclusion; already-claimed inputs settle idempotently without re-dispatch (`#5947`). |
| **3. Provider Fault Recovery & Interrupted Replay Lineage** | `runtime/provider_recovery.rs`<br>`runtime_db/input_evidence_provider_replay.rs`<br>`runtime_db/input_evidence_attempt_turn.rs` | Bounded (`<= 64`) recovery/replay ancestor walk and absence/branch-stop proofs when an input carries `continuity_sources` or `Turn.replay` | Demand-driven ancestor walk inside the same `DEFERRED` transaction via `CachedScopedEvidenceReader`, preserving `RecoverySourceAbsence` / `RecoveryBranchStop` and `ReplaySourceAbsence` invariants; bootstrap constructor continues eagerly validating mandatory roots for `#4976` single-agent isolation. |
| **4. Task Output Verification & Incremental `birth_after` Reads** | `runtime/task_output.rs`<br>`runtime/task_queries.rs`<br>`runtime/run_once_reads.rs`<br>`host/event_read.rs` | `EvidenceLocator (revision, content_digest)` tamper/prune check for `ToolExecution`; `InputQuerySelection { birth_after }` pagination | Scoped `(agent_id, identity_incarnation, evidence_id)` header + prune-tombstone point check; `birth_after` continues using durable `input_evidence_birth_seq` (`BIRTH_ROWS` index). |
| **5. Post-Commit Resident Graph Glue** | `runtime_db/transitions/prepared_input.rs`<br>`runtime/resident_input_evidence.rs`<br>`runtime_db/input_native_birth.rs` | Building `CommittedInputEvidenceDelta`, maintaining `verified_mutation_cursor` / `verified_birth_cursor`, and cloning/running `trim_and_validate()` on every commit | **Retired (Stage 7)**. Writers retain canonical SQLite writes, in-writer `ExistingAdmissionInputProof`, monotonic `input_evidence_revision` and `input_evidence_birth_seq` assignment, `audit_events` / `runtime_index_outbox` atomicity, and post-commit `VersionedEvidenceCache` eviction hooks; `AgentSnapshot` updates only lightweight `SchedulerObserverFacts` from committed `BriefRecord`s and `ExecutionProtocolState`. |

### 2. Publication Token, Cross-Domain Fencing, Post-Read Admissibility & Deletion Serialization

`PublicationToken` (`crates/holon-runtime/src/runtime/mutation_owner.rs:44`) is
`(identity_incarnation, owner_epoch, generation)`—it is **not**
`control_revision`. Furthermore, SQLite `BEGIN DEFERRED` pins its WAL snapshot
on its first SQL read rather than at connection checkout or an earlier RAM load.
Every loaded-agent single-layer read cut must therefore follow this six-part
protocol:

1. **Pre-read `Ready` publication capture**:
   - Capture one coherent `Ready` `AgentSnapshot` publication (`PublicationToken`
     plus expected `control_revision` and any resident `work` / `task` /
     `episode` / `scheduling` domain snapshots used by the request).
   - New turn/work admission runs **only** in normal `Active` posture;
     `Updating` never consumes a stale publication and `Deleting` never admits
     new work.
2. **In-transaction scope, control & cross-domain dependency verification**:
   - Capture `read_gen = cache.current_generation()` while
     `connection.is_autocommit() == true`, then open `BEGIN DEFERRED`.
   - Validate `ContextScopeRead` (`agent_identities` + `agent_states`
     fingerprint, normalized registry status, positive `identity_incarnation`,
     and `control_revision` agreement with the captured `AgentSnapshot`).
   - For every cross-domain `work` or `task` (or `episode` / `scheduling`)
     record, `latest` completion result, set, or empty-set boundary actually
     depended on by the request, verify `(agent_id, identity_incarnation)`
     scope, `work_publication_revision` / `task_publication_revision`,
     record existence, and selection/empty-set boundaries inside the same
     `DEFERRED` transaction (or re-select those records directly inside the same
     `tx`; omit redundant checks only where all write paths are proven to share
     the same fence; introduce **no** new global mutation cursor).
3. **Post-read owner & publication admissibility re-check**:
   - After committing/closing the read-only `DEFERRED` transaction, re-verify on
     `MutationOwner` that the captured owner epoch / publication posture remains
     admissible (guarding against committed-but-not-yet-published writer
     transitions, owner replacement, or concurrent deletion start). On mismatch,
     retry boundedly via `ContextDependencyChanged`.
4. **Unrelated external queue appends**:
   - Concurrent external queue appends that insert `messages` / `queue_entries`
     without advancing `control_revision` or mutating depended domain facts do
     **not** invalidate the read cut, provided selectors never admit unclaimed
     queue rows into the current turn's `input_message_ids`, operator anchor
     window (`TrustedOperator` excludes `queued`, `interrupted`, `quarantined`,
     `withdrawn` queue entries), or turn history.
5. **In-writer scheduler claim re-verification & `#5947` claimed-run idempotency**:
   - Narrow out-of-turn scheduler reads are strictly advisory preflight. Inside
     the writer `BEGIN IMMEDIATE` transaction, claim transitions must re-verify
     candidate eligibility, priority ordering, `queue_entries.status`,
     execution/attempt binding, and active mutual exclusion.
   - Bounded re-selection on `ContextDependencyChanged` / `CanonicalChanged`
     applies **only** prior to durable claim. Once an input is claimed by a run,
     downstream settlement must complete idempotently under that original run
     and must **never** re-dispatch the claimed input (`#5947`).
6. **Deletion serialization before `Preview` return or model delivery**:
   - Cache eviction alone does not serialize in-flight readers. Before returning
     a `Preview` payload or crossing the irrevocable provider request dispatch
     boundary, the runtime must serialize against agent deletion and
     `delete_turn_content` fences, discarding any captured `ContextSnapshot`
     invalidated by concurrent deletion.

### 3. Write-Side OCC, In-Writer Proof Retention & Cache-Hit Verification Matrix

| Boundary / Operation | Pre-Write / Reader Observation | Mandatory In-Writer (`BEGIN IMMEDIATE`) Proof & Re-Verification | Post-Commit Action & Replay Idempotency |
| --- | --- | --- | --- |
| **Incarnation-scoped reads (`CachedScopedEvidenceReader`)** | Pre-`BEGIN` `read_gen`; `ContextScopeRead` `(agent_id, identity_incarnation)` proof | Read-only (`PRAGMA query_only = ON`); **cache hits still verify** `input_evidence_prune_tombstones`, full `EvidenceBodyVersion` vectors (`Turn` `conversation_turn_revisions` + redaction/terminal headers), live `Message` assignment (`conversation_input_assignments`), and live `Attempt` `attempt_turn::for_load`. *(Legacy `ContextDurableRead` `WHERE agent_id = ?1` helpers are not incarnation proofs.)* | `put_if_uninvalidated(key, entry, read_gen)` drops stale snapshot reads across concurrent eviction. |
| **Queue claim & turn admission (`Active` only)** | Narrow `DEFERRED` candidate & protocol-root cut fenced by `PublicationToken` + `control_revision` | Re-verify `Active` registry status, `owner_epoch`, `control_revision`, candidate priority, `queue_entries.status`, execution binding, and single open attempt mutual exclusion; mint canonical `input_evidence_revision` / `input_evidence_birth_seq`. | Bounded retry **only** while unclaimed; once claimed, settle idempotently under original run (`#5947`) via `InputMutationReceipt` / `command_nonce`. |
| **Cleanup, recovery & `Deleting` terminal writes** | None (never authorized by an ordinary read snapshot) | Mint **`ExistingAdmissionInputProof`** (`input_evidence_snapshot.rs:903,3324`) **inside the write transaction before writes**, restricted to same-incarnation `Active` / `Deleting` already-admitted roots, finite derived terminal records, and `work` / `task` ownership; retain `ScopedInputWriter` and atomic `audit_events` / `runtime_index_outbox`. | Exact receipt / `command_nonce` replay idempotency; no duplicate audit or outbox rows. |
| **Turn deletion, retention pruning & agent deletion** | Deletion admission & active-turn exclusion gates | Commit canonical row redaction/deletion and `input_evidence_prune_tombstones` under writer serialization; advance deletion fences that serialize `Preview` and provider dispatch. | Immediately invoke `cache.evict_scoped_keys` / `cache.evict_scope` / `cache.evict_agent` (with `clear_all` poison fallback). |

### 4. Recovery/Replay Absence Proofs, Strict Reference Closure & Constructor Eager Validation (`#4976`)

Retiring `ResidentInputEvidence` must preserve all qualification and failure
classification guarantees currently enforced by `resident_input_evidence.rs` and
`input_evidence_snapshot.rs`:

1. **Scoped `RecoverySourceAbsence` & `RecoveryBranchStop`**
   (`resident_input_evidence.rs:419–460`):
   - An absence observation is scoped strictly to `(recovery_message: EvidenceLocator, source_message_id, source_turn_id, terminal_kind, absent, stop)`.
   - `RecoveryBranchStop::{ReferenceDepth, ProviderLineageDepth, UnprovenSource, TerminalDoesNotPermitRecovery}` and cycle stops are branch-local decisions and must **never** mark the target record globally absent if reached via an independent strict reference path.
2. **Exact `ReplaySourceAbsence`** (`resident_input_evidence.rs:461–488`):
   - Applies exclusively when `turn.replay.reason == "interrupted_queue_claim_reentry"` with non-empty `(source_message_id, source_turn_id)` matching the exact replay `EvidenceLocator`.
3. **Strict reference closure & non-tombstone fault preservation**:
   - Preserve latest completion `Brief (Result) -> Transcript -> IncomingMessage` head declaration, availability, and scope ownership checks, the explicit `WorkExecution` absent-work-item exception (`ExecutionWorkPresence::Absent`), `Attempt -> Turn` attachment proofs, `TaskResult` reply-source validation, and independent strict reference edges.
   - Never conflate cache misses, projection drift, foreign-incarnation rows, SQLite I/O errors, or traversal depth limits with `input_evidence_prune_tombstones`.
4. **Eager bootstrap constructor validation (`#4976`)**:
   - Agent bootstrap / constructor initialization must continue eagerly validating mandatory current-incarnation roots before opening normal admission (validation must **not** be deferred lazily until the first user request).
   - Only when the **same transaction** confirms the current single incarnation may `UnprovenCurrentRecoverySource` and `StrictReferenceMissingWithoutTombstone` (`resident_input_evidence.rs:259–283`) map to `ProviderRecoverySourceUnproven` and `StrictInputEvidenceReferenceMissing` to isolate that single broken agent at startup (`#4976`).
   - Steady-state runtime operations retain typed errors without isolating the agent or silently skipping missing strict references, and must not widen single-agent isolation to unrelated global storage faults.

### 5. Mandatory 7-Stage Whole-Request Rollout & End-to-End Budgets

Every stage switches an **entire request** between the legacy path and the
single-layer path—never mixing half-resident and half-single-layer `InputEvidence`
reads within one request, and never retaining permanent dual-read shadow mode.
Because `input_evidence_revision` and `input_evidence_birth_seq` columns and
canonical writer invariants remain intact throughout Stages 1–7, rolling back to
an older binary at any stage reconstructs `ResidentInputEvidence` cleanly from
SQLite.

1. **Stage 1 — Baseline Budgets & Two-RFC Contract Revision**:
   - Land the Phase 2 contract, consumer mapping, writer OCC/proof matrix,
     standalone index gate, and quantitative budgets in both this RFC and
     [Agent Runtime State and Context Snapshots](./agent-runtime-state-and-context-snapshots.md).
2. **Stage 2A — Zero-DDL Incarnation-Scoped `CachedScopedEvidenceReader` & Reversibly Configurable Defaults**:
   - Implement `CachedScopedEvidenceReader` enforcing `ContextScopeRead`
     `(agent_id, identity_incarnation)` proof, `input_evidence_prune_tombstones`
     exclusion, batched two-step header/version probe + miss-only body/projection
     decode against `VersionedEvidenceCache`, live `Message` turn assignments,
     live `Attempt` turn-attachment proofs, and batched `turn_id IN (...)`
     `turn_transcript_keys`.
   - Raise `DEFAULT_EVIDENCE_CACHE_BYTES` to `256 MiB` (`HOLON_EVIDENCE_CACHE_BYTES`
     override/revert) and `DEFAULT_PREPARATION_MAX_CONNECTIONS` to `8`
     (`runtime.db_readers.preparation_max_connections` override/revert), with
     zero SQLite DDL changes.
3. **Stage 2B — Standalone `tool_executions` Header Covering-Index Migration Gate**:
   - Deliver and verify the `tool_executions` covering-index migration in its
     own dedicated PR under the standalone `~100 GiB` fixture, `EXPLAIN QUERY PLAN`,
     write-amplification, backup, and older-binary compatibility gates
     (coordinating `HEAD_SCHEMA_VERSION` with `#6039` and `#6046`).
4. **Stage 3 — Cold-Read & Loaded `Preview` Whole-Request Switchover**:
   - Switch unloaded cold context reads and loaded `Preview` context capture onto
     `CachedScopedEvidenceReader` with deletion serialization and behavioral
     parity verification.
5. **Stage 4 — Narrow Scheduler & Queue-Claim Decoupling**:
   - Decouple scheduler candidate selection, P1/P2 batching, and queue-claim
     preflight from full-history `ResidentInputEvidence` preparation while
     preserving full in-writer claim re-verification and `#5947` idempotency.
6. **Stage 5 — Provider Recovery, Task Output / Incremental `birth_after` & Claimed Settlement Decoupling**:
   - Switch `provider_recovery`, `task_output` locator verification,
     `birth_after` incremental queries, and claimed `TaskResult` settlement reads
     onto bounded scoped `DEFERRED` cuts + `CachedScopedEvidenceReader`,
     preserving `#4976` eager constructor validation.
7. **Stage 6 — Hot `Admission` & `Execution` Context Switchover**:
   - Gated on Stage 4 scheduler decoupling and meeting the whole-turn budgets
     below: switch loaded `Admission` and `Execution` `ContextSnapshot` capture
     onto the single-layer `DEFERRED` cut + `CachedScopedEvidenceReader` with
     post-read owner/publication re-check and irrevocable delivery deletion
     serialization.
8. **Stage 7 — Retire Preparation Barriers & `ResidentInputEvidence` Sync Glue (Delivered)**:
   - Removed `AgentSnapshot.input_evidence` (replaced by bounded
     `SchedulerObserverFacts` for zero-SQL observer projections),
     `ValidatedRecovery` / `CoverageMiss` / `OwnerChange` /
     `input_evidence_not_prepared` barriers, and in-memory
     `CommittedInputEvidenceDelta` / `CommittedInputQueryAdvance` /
     `ResidentInputEvidence::with_committed` glue (retaining SQLite
     `input_evidence_revision` and `input_evidence_birth_seq` columns,
     `ExistingAdmissionInputProof`, `#4976` eager bootstrap constructor
     validation, and post-commit `VersionedEvidenceCache` eviction).

#### End-to-End Acceptance Budgets & Regression Matrix (Required Before Stage 6/7)

Cache hit ratio alone does **not** authorize hot-path cutover. Stages 3–6 must
benchmark and verify all of the following under (a) warm cache, (b) cache
disabled (`0` bytes) / forced eviction, (c) concurrent `delete_turn_content` /
retention / incarnation change, (d) same-`control_revision` `work`/`task`
mutations, (e) same-ID deleted-agent recreation, (f) `#4976` & `#5947` fault
fixtures, and (g) long-history (`10k+` messages, `30+` turns) + multi-MB
`ToolExecution` fixtures:

- **Reader `DEFERRED` transaction hold time**: warm context/scheduler cut
  `p95 <= 10 ms`, `p99 <= 50 ms` (released strictly before any `.await`,
  provider HTTP call, or subprocess/filesystem I/O);
- **Per-cut SQL query count & payload bytes**: bounded `O(windows + miss_chunks)`
  batched queries (zero per-turn N+1 transcript queries; zero `payload_json`
  bytes transferred on 100% cache hits);
- **Reader-pool checkout wait**: `preparation` and `ordinary` pool checkout
  timeout rate `= 0` under concurrent multi-agent load, with `ordinary` HTTP
  control-plane latency unaffected by `preparation` load;
- **WAL & checkpoint health**: zero long-lived reader pins preventing passive or
  restart WAL truncation;
- **Memory & RSS**: `VersionedEvidenceCache` bounded strictly by `max_bytes`
  (`<= 256 MiB` default) with net host RSS reduction once per-agent
  `ResidentInputEvidence` maps retire in Stage 7;
- **Whole-turn acquisition + claim p95 / p99**: equal or lower end-to-end turn
  preparation p95/p99 compared to resident baseline, and complete elimination of
  multi-second `CoverageMiss` / `ValidatedRecovery` stalls on unrelated external
  queue appends.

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
