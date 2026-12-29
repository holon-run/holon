//! Schema migrations and version tracking.

use anyhow::{bail, Context, Result};
use chrono::Utc;

use crate::schema;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::evidence::{content_hash, upsert_execution_root_entry_unchecked_tx};
use crate::legacy_scheduler_wire::{
    ActivationBinding, ActivationCause, ActivationOrigin, ActivationPriority, ActivationTrust,
    AdmitActivationCommand, WorkDemand,
};
use crate::retired_scheduler_cleanup::retired_scheduler_cleanup_inventory;
use holon_domain::{
    execution_protocol::{
        self, AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
        ExecutionOrigin, ExecutionPriority, ExecutionProtocolState, ExecutionProvenance,
        ExecutionSource, ExecutionSourceIdentity, ExecutionTrust, RejoinFence,
        WorkItemExecutionRecord, WorkItemExecutionState,
    },
    scheduler::SchedulerOwner,
};
use holon_domain::{
    AgentState, ExecutionRootEntry, MessageEnvelope, TaskRecord, WaitConditionRecord,
    WorkItemRecord,
};

mod compatibility;
pub use compatibility::{
    inspect_upgrade, latest_backup_required_base_version, recover_queue_injection_v152, UpgradePlan,
};
mod history;
mod shadow_retirement;
pub use history::{FIRST_FEATURE_VERSION, LAST_FEATURE_VERSION};
pub use shadow_retirement::{V133IndexValidationError, V133Progress};

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const PUBLISHED_MIGRATION_FLOOR: i64 = 25;
pub const RELEASE_BASELINE_TARGET: i64 = 45;
pub const RETIRED_SCHEDULER_SCHEMA_PREDECESSOR: i64 = 46;
pub const AGENT_CANONICAL_RELATIONS_SCHEMA_VERSION: i64 = 59;
pub const CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION: i64 = 66;
pub const CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME: &str = "conversation_input_assignment_repair";
pub const OBSERVER_SYNC_LEGACY_RECONCILE_VERSION: i64 = 67;
pub const OBSERVER_SYNC_LEGACY_RECONCILE_NAME: &str = "observer_sync_legacy_reconcile";
pub const TURN_REPLAY_SOURCE_INDEX_VERSION: i64 = 68;
pub const TURN_REPLAY_SOURCE_INDEX_NAME: &str = "turn_replay_source_index";
pub const TASK_RESULT_SETTLEMENT_OWNER_VERSION: i64 = 69;
pub const TASK_RESULT_SETTLEMENT_OWNER_NAME: &str = "task_result_settlement_nullable_owner";
pub const AGENT_DELETION_RETRY_DEADLINE_VERSION: i64 = 70;
pub const AGENT_DELETION_RETRY_DEADLINE_NAME: &str = "agent_deletion_retry_deadline";
pub const MEMORY_REBUILD_KEYSET_INDEXES_VERSION: i64 = 71;
pub const MEMORY_REBUILD_KEYSET_INDEXES_NAME: &str = "memory_rebuild_keyset_indexes";
pub const WORK_ITEM_AGENT_UPDATED_INDEX_VERSION: i64 = 72;
pub const WORK_ITEM_AGENT_UPDATED_INDEX_NAME: &str = "work_item_agent_updated_index";
pub const CONVERSATION_REPLAY_INPUT_SOURCE_SELECT_SQL: &str = r#"
SELECT
  json_extract(
    replay_turn.payload_json,
    '$.replay.source_message_id'
  ) AS message_id,
  replay_turn.agent_id,
  json_extract(
    replay_turn.payload_json,
    '$.replay.source_turn_id'
  ) AS canonical_turn_id,
  replay_turn.turn_id AS replay_turn_id,
  replay_turn.turn_index AS replay_turn_index,
  replay_turn.created_at AS assigned_at,
  json_type(
    replay_turn.payload_json,
    '$.replay.source_message_id'
  ) = 'text' AS message_id_is_text,
  json_type(
    replay_turn.payload_json,
    '$.replay.source_turn_id'
  ) = 'text' AS source_turn_id_is_text
FROM turn_records AS replay_turn
WHERE json_type(replay_turn.payload_json, '$.replay') = 'object'
"#;
const RELEASE_BASELINE_SCHEMA_TARGET: i64 = 42;
const RELEASE_BASELINE_ID: &str = "v0.30.0-schema-25-to-schema-45";

pub const RETAINED_SCHEDULER_AUDIT_TABLES: &[&str] = &[
    "scheduler_activations",
    "scheduler_activation_settlements",
    "scheduler_activation_sources",
    "scheduler_activation_inputs",
    "scheduler_continuation_admissions",
    "scheduler_protocol_command_results",
    "scheduler_protocol_command_conflict_attempts",
];

pub const RETIRED_SCHEDULER_TABLES: &[&str] = &[
    "scheduler_scenario_hard_blockers",
    "scheduler_scenario_authorities",
    "scheduler_rollout_manifests",
    "scheduler_rollout_preflights",
    "scheduler_shadow_comparisons",
    "scheduler_semantic_shadow_decisions",
    "scheduler_protocol_config",
    "scheduler_protocol_migrations",
    "scheduler_rollout_retirement",
    "scheduler_yield_continuations",
    "scheduler_missing_settlements",
    "scheduler_wait_generations",
    "scheduler_waits",
    "scheduler_activation_authorities",
    "scheduler_agent_dispatch",
    "scheduler_agent_focus",
    "scheduler_agent_slots",
    "scheduler_work_demands",
];

/// Migrations read schema state before writing it. A deferred transaction can
/// fail with `SQLITE_BUSY_SNAPSHOT` (517) when another connection writes
/// between the read snapshot and the write-lock upgrade. `BEGIN IMMEDIATE`
/// takes the write lock up front so contention is absorbed by busy_timeout
/// instead of surfacing as a snapshot-promotion failure.
fn begin_migration_transaction(connection: &mut Connection) -> Result<Transaction<'_>> {
    connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(Into::into)
}

fn migrate_retired_scheduler_schema(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    let inventory = retired_scheduler_cleanup_inventory(&transaction)?;
    if !inventory.is_fixed_point() {
        let open_attempts = inventory.open_execution_attempts();
        let in_flight_work_items = inventory.in_flight_execution_work_items();
        let dequeued_queue_entries = inventory.dequeued_queue_entries();
        let affected_agents = inventory.affected_agents().join(",");
        bail!(
            "retired scheduler schema migration requires a recovery fixed point: \
             open_execution_attempts={open_attempts}, \
             in_flight_execution_work_items={in_flight_work_items}, \
             dequeued_queue_entries={dequeued_queue_entries}, \
             affected_agents={affected_agents}; \
             stop holon, then run `holon debug scheduler-recovery --all-affected` \
             report/apply/report and retry (v0.31.1 remains the supported rollback binary)"
        );
    }

    transaction.execute_batch(
        r#"
DROP TRIGGER IF EXISTS trg_scheduler_agent_focus_insert;
DROP TRIGGER IF EXISTS trg_scheduler_agent_focus_update;
DROP TRIGGER IF EXISTS trg_scheduler_work_demands_preserve_focus;
DROP TRIGGER IF EXISTS trg_scheduler_work_demands_preserve_focus_delete;

DROP TABLE IF EXISTS scheduler_scenario_hard_blockers;
DROP TABLE IF EXISTS scheduler_scenario_authorities;
DROP TABLE IF EXISTS scheduler_rollout_manifests;
DROP TABLE IF EXISTS scheduler_rollout_preflights;
DROP TABLE IF EXISTS scheduler_shadow_comparisons;
DROP TABLE IF EXISTS scheduler_semantic_shadow_decisions;
DROP TABLE IF EXISTS scheduler_protocol_config;
DROP TABLE IF EXISTS scheduler_protocol_migrations;
DROP TABLE IF EXISTS scheduler_rollout_retirement;
DROP TABLE IF EXISTS scheduler_yield_continuations;
DROP TABLE IF EXISTS scheduler_missing_settlements;
DROP TABLE IF EXISTS scheduler_agent_dispatch;
DROP TABLE IF EXISTS scheduler_wait_generations;
DROP TABLE IF EXISTS scheduler_waits;
DROP TABLE IF EXISTS scheduler_activation_authorities;
DROP TABLE IF EXISTS scheduler_agent_focus;
DROP TABLE IF EXISTS scheduler_agent_slots;
DROP TABLE IF EXISTS scheduler_work_demands;
"#,
    )?;

    for table in RETIRED_SCHEDULER_TABLES {
        if table_exists_internal(&transaction, table)? {
            bail!("retired scheduler table {table} remains after schema migration");
        }
    }
    for table in RETAINED_SCHEDULER_AUDIT_TABLES {
        if !table_exists_internal(&transaction, table)? {
            bail!("retained scheduler audit table {table} is missing after schema migration");
        }
    }

    let foreign_key_violation: Option<(String, Option<i64>, String, i64)> = transaction
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    if let Some((table, row_id, parent, foreign_key_id)) = foreign_key_violation {
        bail!(
            "retired scheduler schema migration introduced a foreign key violation: \
             table={table}, row_id={row_id:?}, parent={parent}, foreign_key_id={foreign_key_id}"
        );
    }

    record_migration(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn migrate_scheduler_lifecycle_owners(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let result = (|| -> Result<()> {
        let transaction = begin_migration_transaction(connection)?;
        transaction.execute_batch(
            r#"
DROP INDEX IF EXISTS idx_scheduler_activations_ordinary_admission_fence;
DROP INDEX IF EXISTS idx_scheduler_activations_recovery_admission_fence;

CREATE TABLE scheduler_activation_authorities_v37 (
  agent_id TEXT NOT NULL,
  authority_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  work_item_id TEXT,
  expected_scheduling_generation INTEGER NOT NULL CHECK (expected_scheduling_generation >= 0),
  expected_dispatch_revision INTEGER NOT NULL CHECK (expected_dispatch_revision >= 0),
  consumed_by_activation_id TEXT,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, authority_id),
  UNIQUE (agent_id, activation_id),
  UNIQUE (
    agent_id, authority_id, activation_id, owner_kind, owner_id,
    expected_scheduling_generation
  ),
  UNIQUE (
    agent_id, authority_id, activation_id, work_item_id,
    expected_scheduling_generation
  ),
  CHECK (
    (owner_kind = 'work_item' AND work_item_id = owner_id)
    OR (owner_kind = 'agent_lifecycle' AND work_item_id IS NULL AND owner_id = agent_id)
  ),
  CHECK (
    consumed_by_activation_id IS NULL
    OR consumed_by_activation_id = activation_id
  )
);

CREATE TABLE scheduler_waits_v37 (
  agent_id TEXT NOT NULL,
  wait_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  owner_work_item_id TEXT,
  current_generation INTEGER NOT NULL CHECK (current_generation >= 0),
  payload_json TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, wait_id),
  CHECK (
    (owner_kind = 'work_item' AND owner_work_item_id = owner_id)
    OR (owner_kind = 'agent_lifecycle' AND owner_work_item_id IS NULL AND owner_id = agent_id)
  )
);

CREATE TABLE scheduler_wait_generations_v37 (
  agent_id TEXT NOT NULL,
  wait_id TEXT NOT NULL,
  generation INTEGER NOT NULL CHECK (generation >= 0),
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  owner_work_item_id TEXT,
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN ('active', 'triggered', 'consumed', 'resolved')
  ),
  trigger_id TEXT,
  trigger_generation INTEGER CHECK (trigger_generation IS NULL OR trigger_generation >= 0),
  consuming_activation_id TEXT,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, wait_id, generation),
  CHECK (
    (owner_kind = 'work_item' AND owner_work_item_id = owner_id)
    OR (owner_kind = 'agent_lifecycle' AND owner_work_item_id IS NULL AND owner_id = agent_id)
  ),
  CHECK (
    (trigger_id IS NULL AND trigger_generation IS NULL)
    OR (trigger_id IS NOT NULL AND trigger_generation IS NOT NULL)
  ),
  CHECK (
    (lifecycle_state IN ('active', 'triggered', 'resolved')
      AND consuming_activation_id IS NULL)
    OR (lifecycle_state = 'consumed' AND consuming_activation_id IS NOT NULL)
  )
);

CREATE TABLE scheduler_activations_v37 (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  authority_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  work_item_id TEXT,
  admitted_generation INTEGER NOT NULL CHECK (admitted_generation >= 0),
  admission_kind TEXT NOT NULL CHECK (
    admission_kind IN (
      'scheduling', 'wait_resume', 'lifecycle_external_nudge',
      'settlement_recovery'
    )
  ),
  recovery_for_activation_id TEXT,
  wait_id TEXT,
  wait_generation INTEGER CHECK (wait_generation IS NULL OR wait_generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN (
      'admitted', 'running', 'settled', 'interrupted',
      'cancelled', 'settlement_missing'
    )
  ),
  idempotency_key TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, authority_id),
  UNIQUE (agent_id, idempotency_key),
  UNIQUE (agent_id, activation_id, owner_kind, owner_id, admitted_generation),
  UNIQUE (agent_id, activation_id, work_item_id, admitted_generation),
  CHECK (
    (owner_kind = 'work_item' AND work_item_id = owner_id)
    OR (owner_kind = 'agent_lifecycle' AND work_item_id IS NULL AND owner_id = agent_id)
  ),
  CHECK (
    (admission_kind = 'scheduling'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL)
    OR (admission_kind = 'wait_resume'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NOT NULL
      AND wait_generation IS NOT NULL)
    OR (admission_kind = 'lifecycle_external_nudge'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL
      AND owner_kind = 'agent_lifecycle')
    OR (admission_kind = 'settlement_recovery'
      AND recovery_for_activation_id IS NOT NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL
      AND owner_kind = 'work_item')
  )
);

CREATE TABLE scheduler_agent_slots_v37 (
  agent_id TEXT PRIMARY KEY,
  slot_kind TEXT NOT NULL CHECK (slot_kind IN ('idle', 'running')),
  activation_id TEXT,
  owner_kind TEXT CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT,
  work_item_id TEXT,
  admitted_generation INTEGER CHECK (admitted_generation IS NULL OR admitted_generation >= 0),
  recovery_for_activation_id TEXT,
  updated_at TEXT NOT NULL,
  CHECK (
    (slot_kind = 'idle'
      AND activation_id IS NULL
      AND owner_kind IS NULL
      AND owner_id IS NULL
      AND work_item_id IS NULL
      AND admitted_generation IS NULL
      AND recovery_for_activation_id IS NULL)
    OR (slot_kind = 'running'
      AND activation_id IS NOT NULL
      AND owner_kind IS NOT NULL
      AND owner_id IS NOT NULL
      AND admitted_generation IS NOT NULL
      AND (
        (owner_kind = 'work_item' AND work_item_id = owner_id)
        OR (owner_kind = 'agent_lifecycle' AND work_item_id IS NULL AND owner_id = agent_id)
      ))
  )
);

CREATE TABLE scheduler_agent_dispatch_v37 (
  agent_id TEXT PRIMARY KEY,
  dispatch_kind TEXT NOT NULL CHECK (dispatch_kind IN ('open', 'awaiting')),
  wait_id TEXT,
  wait_generation INTEGER CHECK (wait_generation IS NULL OR wait_generation >= 0),
  dispatch_revision INTEGER NOT NULL CHECK (dispatch_revision >= 0),
  updated_at TEXT NOT NULL,
  CHECK (
    (dispatch_kind = 'open' AND wait_id IS NULL AND wait_generation IS NULL)
    OR (dispatch_kind = 'awaiting' AND wait_id IS NOT NULL AND wait_generation IS NOT NULL)
  )
);

CREATE TABLE scheduler_agent_focus_v37 (
  agent_id TEXT PRIMARY KEY,
  focused_work_item_id TEXT,
  focus_revision INTEGER NOT NULL CHECK (focus_revision >= 0),
  updated_at TEXT NOT NULL
);

CREATE TABLE scheduler_activation_settlements_v37 (
  agent_id TEXT NOT NULL,
  settlement_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, settlement_id),
  UNIQUE (agent_id, activation_id)
);

CREATE TABLE scheduler_missing_settlements_v37 (
  agent_id TEXT NOT NULL,
  missing_settlement_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, missing_settlement_id),
  UNIQUE (agent_id, activation_id)
);

CREATE TABLE scheduler_continuation_admissions_v37 (
  agent_id TEXT NOT NULL,
  admission_id TEXT NOT NULL,
  settlement_id TEXT NOT NULL,
  completed_work_item_id TEXT NOT NULL,
  caller_work_item_id TEXT NOT NULL,
  expected_caller_generation INTEGER NOT NULL CHECK (expected_caller_generation >= 0),
  admitted_caller_generation INTEGER NOT NULL CHECK (admitted_caller_generation >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, admission_id),
  UNIQUE (agent_id, settlement_id)
);

CREATE TABLE scheduler_activation_sources_v37 (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  source_kind TEXT NOT NULL CHECK (
    source_kind IN ('task_rejoin', 'operator_input')
  ),
  source_identity TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, source_kind, source_identity)
);

CREATE TABLE scheduler_activation_inputs_v37 (
  agent_id TEXT NOT NULL,
  attachment_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  expected_scheduling_generation INTEGER NOT NULL CHECK (
    expected_scheduling_generation > 0
  ),
  expected_dispatch_revision INTEGER NOT NULL CHECK (
    expected_dispatch_revision >= 0
  ),
  message_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  boundary TEXT NOT NULL,
  round INTEGER NOT NULL CHECK (round >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, attachment_id),
  UNIQUE (agent_id, message_id)
);

CREATE TABLE scheduler_yield_continuations_v37 (
  agent_id TEXT NOT NULL,
  continuation_id TEXT NOT NULL,
  source_work_item_id TEXT NOT NULL,
  source_generation INTEGER NOT NULL CHECK (source_generation >= 0),
  target_work_item_id TEXT NOT NULL,
  target_generation INTEGER NOT NULL CHECK (target_generation >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, continuation_id),
  UNIQUE (agent_id, source_work_item_id),
  CHECK (source_work_item_id != target_work_item_id)
);

INSERT INTO scheduler_activation_authorities_v37
SELECT
  agent_id, authority_id, activation_id, 'work_item', work_item_id, work_item_id,
  expected_scheduling_generation, expected_dispatch_revision,
  consumed_by_activation_id, payload_json, created_at
FROM scheduler_activation_authorities;

INSERT INTO scheduler_waits_v37
SELECT
  agent_id, wait_id, 'work_item', owner_work_item_id, owner_work_item_id,
  current_generation, payload_json, updated_at
FROM scheduler_waits;

INSERT INTO scheduler_wait_generations_v37
SELECT
  agent_id, wait_id, generation, 'work_item', owner_work_item_id,
  owner_work_item_id, lifecycle_state, trigger_id, trigger_generation,
  consuming_activation_id, payload_json, created_at, updated_at
FROM scheduler_wait_generations;

INSERT INTO scheduler_activations_v37
SELECT
  agent_id, activation_id, authority_id, 'work_item', work_item_id, work_item_id,
  admitted_generation, admission_kind, recovery_for_activation_id, wait_id,
  wait_generation, lifecycle_state, idempotency_key, payload_json,
  created_at, updated_at
FROM scheduler_activations;

INSERT INTO scheduler_agent_slots_v37
SELECT
  agent_id, slot_kind, activation_id,
  CASE WHEN slot_kind = 'running' THEN 'work_item' END,
  CASE WHEN slot_kind = 'running' THEN work_item_id END,
  work_item_id, admitted_generation, recovery_for_activation_id, updated_at
FROM scheduler_agent_slots;

INSERT INTO scheduler_agent_dispatch_v37
SELECT
  agent_id, dispatch_kind, wait_id, wait_generation, dispatch_revision, updated_at
FROM scheduler_agent_dispatch;

INSERT INTO scheduler_agent_focus_v37
SELECT agent_id, focused_work_item_id, focus_revision, updated_at
FROM scheduler_agent_focus;

INSERT INTO scheduler_activation_settlements_v37
SELECT agent_id, settlement_id, activation_id, payload_json, created_at
FROM scheduler_activation_settlements;

INSERT INTO scheduler_missing_settlements_v37
SELECT agent_id, missing_settlement_id, activation_id, payload_json, created_at
FROM scheduler_missing_settlements;

INSERT INTO scheduler_continuation_admissions_v37
SELECT
  agent_id, admission_id, settlement_id, completed_work_item_id,
  caller_work_item_id, expected_caller_generation, admitted_caller_generation,
  payload_json, created_at
FROM scheduler_continuation_admissions;

INSERT INTO scheduler_activation_sources_v37
SELECT
  agent_id, activation_id, source_kind, source_identity, payload_json, created_at
FROM scheduler_activation_sources;

INSERT INTO scheduler_activation_inputs_v37
SELECT
  agent_id, attachment_id, activation_id, work_item_id,
  expected_scheduling_generation, expected_dispatch_revision, message_id,
  turn_id, boundary, round, payload_json, created_at
FROM scheduler_activation_inputs;

INSERT INTO scheduler_yield_continuations_v37
SELECT
  agent_id, continuation_id, source_work_item_id, source_generation,
  target_work_item_id, target_generation, payload_json, created_at
FROM scheduler_yield_continuations;

DROP TRIGGER IF EXISTS trg_scheduler_agent_focus_insert;
DROP TRIGGER IF EXISTS trg_scheduler_agent_focus_update;
DROP TRIGGER IF EXISTS trg_scheduler_work_demands_preserve_focus;
DROP TRIGGER IF EXISTS trg_scheduler_work_demands_preserve_focus_delete;

DROP TABLE scheduler_activation_inputs;
DROP TABLE scheduler_activation_sources;
DROP TABLE scheduler_yield_continuations;
DROP TABLE scheduler_continuation_admissions;
DROP TABLE scheduler_missing_settlements;
DROP TABLE scheduler_activation_settlements;
DROP TABLE scheduler_agent_dispatch;
DROP TABLE scheduler_agent_focus;
DROP TABLE scheduler_agent_slots;
DROP TABLE scheduler_wait_generations;
DROP TABLE scheduler_waits;
DROP TABLE scheduler_activations;
DROP TABLE scheduler_activation_authorities;

ALTER TABLE scheduler_activation_authorities_v37
  RENAME TO scheduler_activation_authorities;
ALTER TABLE scheduler_waits_v37 RENAME TO scheduler_waits;
ALTER TABLE scheduler_wait_generations_v37 RENAME TO scheduler_wait_generations;
ALTER TABLE scheduler_activations_v37 RENAME TO scheduler_activations;
ALTER TABLE scheduler_agent_slots_v37 RENAME TO scheduler_agent_slots;
ALTER TABLE scheduler_agent_dispatch_v37 RENAME TO scheduler_agent_dispatch;
ALTER TABLE scheduler_agent_focus_v37 RENAME TO scheduler_agent_focus;
ALTER TABLE scheduler_activation_settlements_v37
  RENAME TO scheduler_activation_settlements;
ALTER TABLE scheduler_missing_settlements_v37
  RENAME TO scheduler_missing_settlements;
ALTER TABLE scheduler_continuation_admissions_v37
  RENAME TO scheduler_continuation_admissions;
ALTER TABLE scheduler_activation_sources_v37
  RENAME TO scheduler_activation_sources;
ALTER TABLE scheduler_activation_inputs_v37
  RENAME TO scheduler_activation_inputs;
ALTER TABLE scheduler_yield_continuations_v37
  RENAME TO scheduler_yield_continuations;

CREATE UNIQUE INDEX idx_scheduler_activations_ordinary_admission_fence
  ON scheduler_activations(
    agent_id, owner_kind, owner_id, admitted_generation
  )
  WHERE admission_kind IN ('scheduling', 'wait_resume', 'lifecycle_external_nudge');

CREATE UNIQUE INDEX idx_scheduler_activations_recovery_admission_fence
  ON scheduler_activations(
    agent_id, owner_kind, owner_id, admitted_generation,
    recovery_for_activation_id
  )
  WHERE admission_kind = 'settlement_recovery';

CREATE INDEX IF NOT EXISTS idx_scheduler_wait_generations_state
  ON scheduler_wait_generations(agent_id, lifecycle_state);
CREATE INDEX IF NOT EXISTS idx_scheduler_activations_state
  ON scheduler_activations(agent_id, lifecycle_state);
CREATE INDEX IF NOT EXISTS idx_scheduler_activation_inputs_activation
  ON scheduler_activation_inputs(agent_id, activation_id, round);
"#,
        )?;
        transaction.execute(
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            (
                migration.version,
                migration.name,
                Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ),
        )?;
        transaction.commit()?;
        Ok(())
    })();
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    result
}

fn preflight_work_item_focus(connection: &Connection) -> Result<()> {
    let invalid_agent_focus = connection
        .query_row(
            "SELECT a.agent_id, a.current_work_item_id,
                    COALESCE(w.agent_id, '<missing>'), COALESCE(w.state, '<missing>')
             FROM agent_states a
             LEFT JOIN work_items w ON w.work_item_id = a.current_work_item_id
             WHERE a.current_work_item_id IS NOT NULL
               AND (
                 w.work_item_id IS NULL
                 OR w.agent_id != a.agent_id
                 OR w.state != 'open'
               )
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((agent_id, work_item_id, owner_agent_id, state)) = invalid_agent_focus {
        bail!(
            "work item focus migration found invalid canonical focus: agent_id={agent_id}, work_item_id={work_item_id}, owner_agent_id={owner_agent_id}, state={state}"
        );
    }

    let invalid_legacy_focus = connection
        .query_row(
            "SELECT work_item_id, agent_id, state
             FROM work_items
             WHERE current_focus != 0 AND state != 'open'
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((work_item_id, agent_id, state)) = invalid_legacy_focus {
        bail!(
            "work item focus migration found invalid legacy focus: agent_id={agent_id}, work_item_id={work_item_id}, state={state}"
        );
    }

    let duplicate_legacy_focus = connection
        .query_row(
            "SELECT agent_id, COUNT(*), GROUP_CONCAT(work_item_id, ',')
             FROM work_items
             WHERE current_focus != 0
             GROUP BY agent_id
             HAVING COUNT(*) > 1
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((agent_id, count, work_item_ids)) = duplicate_legacy_focus {
        bail!(
            "work item focus migration found multiple legacy focuses: agent_id={agent_id}, count={count}, work_item_ids={work_item_ids}"
        );
    }

    let conflicting_focus = connection
        .query_row(
            "SELECT a.agent_id, a.current_work_item_id, w.work_item_id
             FROM agent_states a
             JOIN work_items w
               ON w.agent_id = a.agent_id
              AND w.current_focus != 0
             WHERE a.current_work_item_id IS NOT NULL
               AND a.current_work_item_id != w.work_item_id
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((agent_id, canonical_id, legacy_id)) = conflicting_focus {
        bail!(
            "work item focus migration found conflicting focus facts: agent_id={agent_id}, canonical_work_item_id={canonical_id}, legacy_work_item_id={legacy_id}"
        );
    }

    let orphaned_legacy_focus = connection
        .query_row(
            "SELECT w.agent_id, w.work_item_id
             FROM work_items w
             LEFT JOIN agent_states a ON a.agent_id = w.agent_id
             WHERE w.current_focus != 0 AND a.agent_id IS NULL
             LIMIT 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((agent_id, work_item_id)) = orphaned_legacy_focus {
        bail!(
            "work item focus migration cannot backfill legacy focus without agent state: agent_id={agent_id}, work_item_id={work_item_id}"
        );
    }
    Ok(())
}

fn migrate_work_item_focus(connection: &Connection) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT a.agent_id, a.current_work_item_id, a.payload_json,
                (
                  SELECT w.work_item_id
                  FROM work_items w
                  WHERE w.agent_id = a.agent_id AND w.current_focus != 0
                  LIMIT 1
                )
         FROM agent_states a",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(statement);

    for (agent_id, canonical_id, payload_json, legacy_id) in rows {
        let selected_id = canonical_id.or(legacy_id);
        let mut state: AgentState = serde_json::from_str(&payload_json)
            .with_context(|| format!("decoding agent state {agent_id} for focus migration"))?;
        if state.id != agent_id {
            bail!(
                "work item focus migration found agent payload identity mismatch: row_agent_id={agent_id}, payload_agent_id={}",
                state.id
            );
        }
        if state.current_work_item_id != selected_id {
            state.current_work_item_id = selected_id.clone();
            connection.execute(
                "UPDATE agent_states
                 SET current_work_item_id = ?1, payload_json = ?2
                 WHERE agent_id = ?3",
                params![selected_id, serde_json::to_string(&state)?, agent_id],
            )?;
        }
    }
    connection.execute("UPDATE work_items SET current_focus = 0", [])?;
    Ok(())
}

fn migrate_scheduler_internal_followup_admission(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let result = (|| -> Result<()> {
        let transaction = begin_migration_transaction(connection)?;
        transaction.execute_batch(
            r#"
DROP INDEX IF EXISTS idx_scheduler_activations_ordinary_admission_fence;
DROP INDEX IF EXISTS idx_scheduler_activations_recovery_admission_fence;

CREATE TABLE scheduler_activation_sources_v42 (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  source_kind TEXT NOT NULL CHECK (
    source_kind IN ('task_rejoin', 'operator_input', 'internal_followup')
  ),
  source_identity TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, source_kind, source_identity)
);

INSERT INTO scheduler_activation_sources_v42
SELECT * FROM scheduler_activation_sources;

DROP TABLE scheduler_activation_sources;
ALTER TABLE scheduler_activation_sources_v42
  RENAME TO scheduler_activation_sources;

CREATE TABLE scheduler_activations_v42 (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  authority_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  work_item_id TEXT,
  admitted_generation INTEGER NOT NULL CHECK (admitted_generation >= 0),
  admission_kind TEXT NOT NULL CHECK (
    admission_kind IN (
      'scheduling', 'wait_resume', 'lifecycle_external_nudge',
      'internal_followup', 'settlement_recovery'
    )
  ),
  recovery_for_activation_id TEXT,
  wait_id TEXT,
  wait_generation INTEGER CHECK (wait_generation IS NULL OR wait_generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN (
      'admitted', 'running', 'settled', 'interrupted',
      'cancelled', 'settlement_missing'
    )
  ),
  idempotency_key TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, authority_id),
  UNIQUE (agent_id, idempotency_key),
  UNIQUE (agent_id, activation_id, owner_kind, owner_id, admitted_generation),
  UNIQUE (agent_id, activation_id, work_item_id, admitted_generation),
  CHECK (
    (owner_kind = 'work_item' AND work_item_id = owner_id)
    OR (owner_kind = 'agent_lifecycle' AND work_item_id IS NULL AND owner_id = agent_id)
  ),
  CHECK (
    (admission_kind IN ('scheduling', 'internal_followup')
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL)
    OR (admission_kind = 'wait_resume'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NOT NULL
      AND wait_generation IS NOT NULL)
    OR (admission_kind = 'lifecycle_external_nudge'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL
      AND owner_kind = 'agent_lifecycle')
    OR (admission_kind = 'settlement_recovery'
      AND recovery_for_activation_id IS NOT NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL
      AND owner_kind = 'work_item')
  )
);

INSERT INTO scheduler_activations_v42
SELECT * FROM scheduler_activations;

DROP TABLE scheduler_activations;
ALTER TABLE scheduler_activations_v42 RENAME TO scheduler_activations;

CREATE INDEX idx_scheduler_activations_state
  ON scheduler_activations(agent_id, lifecycle_state);

CREATE UNIQUE INDEX idx_scheduler_activations_ordinary_admission_fence
  ON scheduler_activations(
    agent_id, owner_kind, owner_id, admitted_generation
  )
  WHERE admission_kind IN (
    'scheduling', 'wait_resume', 'lifecycle_external_nudge', 'internal_followup'
  );

CREATE UNIQUE INDEX idx_scheduler_activations_recovery_admission_fence
  ON scheduler_activations(
    agent_id, owner_kind, owner_id, admitted_generation,
    recovery_for_activation_id
  )
  WHERE admission_kind = 'settlement_recovery';
"#,
        )?;
        transaction.execute(
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            (
                migration.version,
                migration.name,
                Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ),
        )?;
        transaction.commit()?;
        Ok(())
    })();
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    result
}

fn migrate_acp_thinking_level_support(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    apply_acp_thinking_level_support_transaction(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn apply_acp_thinking_level_support_transaction(
    transaction: &Transaction<'_>,
    migration: &Migration,
) -> Result<()> {
    if table_exists_internal(transaction, "acp_model_requests")? {
        let columns = transaction
            .prepare("PRAGMA table_info(acp_model_requests)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns.iter().any(|column| column == "thinking_level") {
            transaction
                .execute_batch("ALTER TABLE acp_model_requests ADD COLUMN thinking_level TEXT;")?;
        }
        if !columns.iter().any(|column| column == "thinking_revision") {
            transaction.execute_batch(
                "ALTER TABLE acp_model_requests ADD COLUMN thinking_revision INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
    }
    if table_exists_internal(transaction, "acp_profile_model_choices")? {
        let columns = transaction
            .prepare("PRAGMA table_info(acp_profile_model_choices)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns
            .iter()
            .any(|column| column == "thinking_choices_json")
        {
            transaction.execute_batch(
                "ALTER TABLE acp_profile_model_choices ADD COLUMN thinking_choices_json TEXT;",
            )?;
        }
    }
    record_migration(transaction, migration)?;
    Ok(())
}

fn migrate_deletion_handoff_policy_v2(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
    let result = (|| -> Result<()> {
        let transaction = begin_migration_transaction(connection)?;
        if table_exists_internal(&transaction, "deletion_handoffs")? {
            let columns = transaction
                .prepare("PRAGMA table_info(deletion_handoffs)")?
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if !columns.iter().any(|column| column == "identity_status") {
                transaction.execute_batch(
                    r#"
CREATE TABLE deletion_handoffs_v2 (
    deletion_id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    policy_version INTEGER NOT NULL CHECK(policy_version IN (1, 2)),
    handed_off_at TEXT,
    completed_at TEXT,
    identity_status TEXT,
    identity_phase TEXT,
    identity_blocker TEXT,
    previous_policy_version INTEGER,
    migrated_at TEXT,
    migrated_by TEXT,
    migration_reason TEXT,
    UNIQUE (deletion_id, incarnation),
    CHECK(completed_at IS NULL OR handed_off_at IS NOT NULL)
);
INSERT INTO deletion_handoffs_v2 (
    deletion_id,
    agent_id,
    incarnation,
    policy_version,
    handed_off_at,
    completed_at,
    identity_status,
    identity_phase
)
SELECT
    deletion_id,
    agent_id,
    incarnation,
    policy_version,
    handed_off_at,
    completed_at,
    CASE WHEN completed_at IS NOT NULL THEN 'completed' ELSE NULL END,
    CASE WHEN completed_at IS NOT NULL THEN 'finalize' ELSE NULL END
FROM deletion_handoffs;
DROP TABLE deletion_handoffs;
ALTER TABLE deletion_handoffs_v2 RENAME TO deletion_handoffs;
CREATE INDEX idx_deletion_handoff_owner ON deletion_handoffs(agent_id, incarnation);
"#,
                )?;
            }
        }
        if table_exists_internal(&transaction, "deletion_resources")? {
            let columns = transaction
                .prepare("PRAGMA table_info(deletion_resources)")?
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if !columns.iter().any(|column| column == "evidence_basis") {
                transaction.execute_batch(
                    "ALTER TABLE deletion_resources ADD COLUMN evidence_basis TEXT;",
                )?;
            }
        }
        record_migration(&transaction, migration)?;
        transaction.commit()?;
        Ok(())
    })();
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    result?;
    if table_exists_on_connection(connection, "deletion_resources")? {
        let violations: i64 = connection.query_row(
            "SELECT COUNT(*) FROM pragma_foreign_key_check('deletion_resources')",
            [],
            |row| row.get(0),
        )?;
        if violations != 0 {
            bail!(
                "deletion_handoff_policy_v2 left {violations} foreign-key violations on deletion_resources"
            );
        }
    }
    Ok(())
}

fn table_exists_on_connection(connection: &Connection, name: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )?)
}

fn migrate_provider_quota_incident_collateral_denials(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    if table_exists_tx(&transaction, "provider_quota_incidents")? {
        let columns = transaction
            .prepare("PRAGMA table_info(provider_quota_incidents)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns.iter().any(|column| column == "collateral_denials") {
            transaction.execute_batch(
                "ALTER TABLE provider_quota_incidents
                   ADD COLUMN collateral_denials INTEGER NOT NULL DEFAULT 0
                   CHECK (collateral_denials >= 0);",
            )?;
        }
    }
    record_migration(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn migrate_wait_trigger_identity(connection: &mut Connection, migration: &Migration) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    apply_wait_trigger_identity_transaction(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn apply_wait_trigger_identity_transaction(
    transaction: &Transaction<'_>,
    migration: &Migration,
) -> Result<()> {
    if table_exists_internal(&transaction, "wait_conditions")? {
        let columns = transaction
            .prepare("PRAGMA table_info(wait_conditions)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns.iter().any(|column| column == "trigger_message_id") {
            transaction
                .execute_batch("ALTER TABLE wait_conditions ADD COLUMN trigger_message_id TEXT;")?;
        }
        if !columns.iter().any(|column| column == "triggered_at") {
            transaction
                .execute_batch("ALTER TABLE wait_conditions ADD COLUMN triggered_at TEXT;")?;
        }
        transaction.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS wait_conditions_trigger_message
               ON wait_conditions(agent_id, trigger_message_id)
               WHERE trigger_message_id IS NOT NULL;",
        )?;
    }
    record_migration(&transaction, migration)?;
    Ok(())
}

fn migrate_wait_unresolved_owner_uniqueness(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    apply_wait_unresolved_owner_uniqueness_transaction(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn apply_wait_unresolved_owner_uniqueness_transaction(
    transaction: &Transaction<'_>,
    migration: &Migration,
) -> Result<()> {
    if table_exists_internal(&transaction, "wait_conditions")? {
        converge_unresolved_wait_owners(&transaction)?;
        transaction.execute_batch(migration.sql)?;
    }
    record_migration(&transaction, migration)?;
    Ok(())
}

fn migrate_wait_protocol_cutover(connection: &mut Connection, migration: &Migration) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    apply_wait_protocol_cutover_transaction(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn apply_wait_protocol_cutover_transaction(
    transaction: &Transaction<'_>,
    migration: &Migration,
) -> Result<()> {
    let has_execution_attempts =
        table_exists_internal(&transaction, "execution_protocol_attempts")?;
    if has_execution_attempts {
        let attempts = transaction
            .prepare(
                "SELECT attempt_id, payload_json
                 FROM execution_protocol_attempts",
            )?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (attempt_id, payload_json) in attempts {
            let mut payload: serde_json::Value =
                serde_json::from_str(&payload_json).with_context(|| {
                    format!("decoding execution attempt {attempt_id} during cutover")
                })?;
            let source_message_id = payload
                .get("source_message_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let Some(identity) = payload
                .get_mut("source")
                .and_then(|source| source.get_mut("identity"))
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            if identity.get("kind").and_then(serde_json::Value::as_str) != Some("triggered_wait")
                || identity.contains_key("trigger_message_id")
            {
                continue;
            }
            let Some(trigger_message_id) = source_message_id else {
                continue;
            };
            identity.insert(
                "trigger_message_id".into(),
                serde_json::Value::String(trigger_message_id),
            );
            identity.remove("wait_generation");
            identity.remove("trigger_id");
            identity.remove("trigger_generation");
            let normalized_identity = serde_json::Value::Object(identity.clone());
            transaction.execute(
                "UPDATE execution_protocol_attempts
                 SET source_identity_json = ?1,
                     payload_json = ?2
                 WHERE attempt_id = ?3",
                params![
                    serde_json::to_string(&normalized_identity)?,
                    serde_json::to_string(&payload)?,
                    attempt_id,
                ],
            )?;
        }
    }

    let has_wait_conditions = table_exists_internal(&transaction, "wait_conditions")?;
    if !has_wait_conditions {
        record_migration(&transaction, migration)?;
        return Ok(());
    }
    let has_work_items = table_exists_internal(&transaction, "work_items")?;
    let has_execution_work_items =
        table_exists_internal(&transaction, "execution_protocol_work_items")?;

    let waits = transaction
        .prepare(
            "SELECT payload_json
             FROM wait_conditions
             WHERE status IN ('active', 'triggered')
             ORDER BY created_at ASC, wait_condition_id ASC",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let now = Utc::now();
    for payload_json in waits {
        let mut wait: WaitConditionRecord = serde_json::from_str(&payload_json)
            .context("decoding unresolved wait during protocol cutover")?;
        let original_updated_at = wait.updated_at;
        wait.status = holon_domain::WaitConditionStatus::Cancelled;
        wait.updated_at = now;
        wait.resolved_at = None;
        wait.cancelled_at = Some(now);
        let mut continuation = wait
            .continuation
            .take()
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(object) = continuation.as_object_mut() {
            object.insert(
                "cancel_reason".into(),
                serde_json::Value::String("protocol_cutover".into()),
            );
        } else {
            continuation = serde_json::json!({
                "legacy_continuation": continuation,
                "cancel_reason": "protocol_cutover",
            });
        }
        wait.continuation = Some(continuation);
        transaction.execute(
            "UPDATE wait_conditions
             SET status = 'cancelled',
                 updated_at = ?1,
                 resolved_at = NULL,
                 cancelled_at = ?1,
                 continuation_json = ?2,
                 payload_json = ?3
             WHERE wait_condition_id = ?4",
            params![
                timestamp(now),
                wait.continuation
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                serde_json::to_string(&wait)?,
                wait.id,
            ],
        )?;

        let Some(work_item_id) = wait.work_item_id.as_deref() else {
            continue;
        };
        if !has_work_items {
            continue;
        }
        let work_item_payload = transaction
            .query_row(
                "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
                [work_item_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(work_item_payload) = work_item_payload else {
            continue;
        };
        let mut work_item: WorkItemRecord = serde_json::from_str(&work_item_payload)
            .with_context(|| format!("decoding WorkItem {work_item_id} during wait cutover"))?;
        let owns_blocker = wait.source.as_deref() == Some("WaitFor")
            && work_item.state == holon_domain::work_item::WorkItemState::Open
            && work_item.blocked_by.as_deref() == Some(wait.waiting_for.as_str())
            && work_item.updated_at == original_updated_at;
        if owns_blocker {
            work_item.revision = work_item
                .revision
                .checked_add(1)
                .context("WorkItem revision overflow during wait cutover")?;
            work_item.blocked_by = None;
            work_item.recheck_at = None;
            work_item.recheck_consumed_at = None;
            work_item.updated_at = now;
            transaction.execute(
                "UPDATE work_items
                 SET revision = ?1,
                     updated_at = ?2,
                     blocked_by = NULL,
                     recheck_at = NULL,
                     recheck_consumed_at = NULL,
                     payload_json = ?3
                 WHERE work_item_id = ?4",
                params![
                    i64::try_from(work_item.revision)
                        .context("WorkItem revision exceeds SQLite range")?,
                    timestamp(now),
                    serde_json::to_string(&work_item)?,
                    work_item_id,
                ],
            )?;
        }
    }

    if has_execution_work_items {
        let waiting = transaction
            .prepare(
                "SELECT agent_id, work_item_id, payload_json
                 FROM execution_protocol_work_items
                 WHERE lifecycle_state = 'waiting'",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (agent_id, work_item_id, execution_payload) in waiting {
            let mut execution: WorkItemExecutionRecord = serde_json::from_str(&execution_payload)
                .with_context(|| {
                format!("decoding WorkItem execution {work_item_id} during wait cutover")
            })?;
            let WorkItemExecutionState::Waiting {
                generation,
                wait: reference,
            } = &execution.state
            else {
                continue;
            };
            let unresolved = transaction
                .query_row(
                    "SELECT 1
                     FROM wait_conditions
                     WHERE wait_condition_id = ?1
                       AND status IN ('active', 'triggered')",
                    [&reference.wait_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if unresolved {
                continue;
            }
            if has_work_items {
                if let Some(source_revision) = transaction
                    .query_row(
                        "SELECT revision FROM work_items WHERE work_item_id = ?1",
                        [&work_item_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                {
                    execution.source_revision = u64::try_from(source_revision)
                        .context("WorkItem source revision is negative during wait cutover")?
                        .max(1);
                }
            }
            let generation = generation
                .checked_add(1)
                .context("WorkItem scheduling generation overflow during wait cutover")?;
            execution.state = WorkItemExecutionState::Runnable {
                generation,
                recovery_ref: Some("protocol_cutover".into()),
            };
            transaction.execute(
                "UPDATE execution_protocol_work_items
                 SET source_revision = ?1,
                     generation = ?2,
                     lifecycle_state = 'runnable',
                     payload_json = ?3
                 WHERE agent_id = ?4 AND work_item_id = ?5",
                params![
                    i64::try_from(execution.source_revision)
                        .context("WorkItem source revision exceeds SQLite range")?,
                    i64::try_from(execution.generation())
                        .context("WorkItem generation exceeds SQLite range")?,
                    serde_json::to_string(&execution)?,
                    agent_id,
                    work_item_id,
                ],
            )?;
        }
    }

    record_migration(&transaction, migration)?;
    Ok(())
}

fn record_migration(transaction: &Transaction<'_>, migration: &Migration) -> Result<()> {
    transaction.execute(
        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
        (
            migration.version,
            migration.name,
            Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ),
    )?;
    Ok(())
}

// Keep the migration and its INDEXED BY reader identical. Only exceptions
// occupy space; invalid JSON must survive both upgrade and subsequent writes.
macro_rules! tombstone_exception_v140 {
    () => {
        r#"status='deleted' AND CASE
          WHEN json_valid(payload_json)=0 THEN 1
          ELSE json_type(payload_json,'$.agent_id') IS NOT 'text'
            OR json_extract(payload_json,'$.agent_id') IS NOT agent_id
            OR json_extract(payload_json,'$.status') IS NOT 'deleted'
            OR json_type(payload_json,'$.incarnation') IS NOT 'integer'
            OR typeof(json_extract(payload_json,'$.incarnation')) != 'integer'
            OR json_extract(payload_json,'$.incarnation') <= 0
            OR json_type(payload_json,'$.deleted_at') IS NOT 'text'
            OR json_type(payload_json,'$.archived_at') IS NOT NULL
            OR archived_at IS NULL
            OR archived_at NOT GLOB '????-??-??T??:??:??.[0-9][0-9][0-9]Z'
            OR (json_extract(payload_json,'$.deleted_at') IS NOT archived_at
              AND json_extract(payload_json,'$.deleted_at') IS NOT replace(archived_at,'.000Z','Z')
              AND json_extract(payload_json,'$.deleted_at') NOT GLOB
                  substr(archived_at,1,23) || '[0-9][0-9][0-9]Z'
              AND json_extract(payload_json,'$.deleted_at') NOT GLOB
                  substr(archived_at,1,23) || '[0-9][0-9][0-9][0-9][0-9][0-9]Z')
          END"#
    };
}

pub const STARTUP_TOMBSTONE_EXCEPTIONS: &str = concat!(
    "SELECT agent_id FROM agent_identities INDEXED BY idx_startup_tombstone_exceptions WHERE ",
    tombstone_exception_v140!()
);

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "runtime_db_foundation",
        sql: r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
  version INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS storage_domains (
  domain TEXT PRIMARY KEY,
  schema_version INTEGER NOT NULL,
  import_status TEXT NOT NULL,
  canonical_source TEXT NOT NULL,
  source_checkpoint_json TEXT,
  imported_at TEXT,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agents (
  agent_id TEXT PRIMARY KEY,
  status TEXT,
  visibility TEXT,
  ownership TEXT,
  profile_preset TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT
);

CREATE TABLE IF NOT EXISTS audit_events (
  audit_event_id TEXT PRIMARY KEY,
  event_seq INTEGER,
  agent_id TEXT,
  kind TEXT NOT NULL,
  created_at TEXT NOT NULL,
  data_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_storage_domains_import_status
  ON storage_domains(import_status);

CREATE INDEX IF NOT EXISTS idx_agents_status
  ON agents(status);

CREATE INDEX IF NOT EXISTS idx_audit_events_agent_created
  ON audit_events(agent_id, created_at);

CREATE INDEX IF NOT EXISTS idx_audit_events_event_seq
  ON audit_events(event_seq);
"#,
    },
    Migration {
        version: 2,
        name: "work_items_current_state",
        sql: r#"
CREATE TABLE IF NOT EXISTS work_items (
  work_item_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  state TEXT NOT NULL,
  objective TEXT NOT NULL,
  plan_status TEXT,
  readiness TEXT,
  revision INTEGER NOT NULL,
  current_focus INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  plan_artifact_path TEXT,
  last_turn_id TEXT,
  last_message_id TEXT,
  causation_id TEXT,
  correlation_id TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_work_items_agent
  ON work_items(agent_id);

CREATE INDEX IF NOT EXISTS idx_work_items_state
  ON work_items(state);

CREATE INDEX IF NOT EXISTS idx_work_items_readiness
  ON work_items(readiness);

CREATE INDEX IF NOT EXISTS idx_work_items_current_focus
  ON work_items(agent_id, current_focus);
"#,
    },
    Migration {
        version: 3,
        name: "tasks_current_state",
        sql: r#"
CREATE TABLE IF NOT EXISTS tasks (
  task_id TEXT PRIMARY KEY,
  owner_agent_id TEXT NOT NULL,
  parent_agent_id TEXT,
  child_agent_id TEXT,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  summary TEXT,
  input_target TEXT,
  wait_policy TEXT,
  output_path TEXT,
  result_summary TEXT,
  exit_status INTEGER,
  terminal_reentry INTEGER NOT NULL DEFAULT 0,
  revision INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  last_turn_id TEXT,
  last_message_id TEXT,
  causation_id TEXT,
  correlation_id TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tasks_owner_agent
  ON tasks(owner_agent_id);

CREATE INDEX IF NOT EXISTS idx_tasks_parent_agent
  ON tasks(parent_agent_id);

CREATE INDEX IF NOT EXISTS idx_tasks_child_agent
  ON tasks(child_agent_id);

CREATE INDEX IF NOT EXISTS idx_tasks_status
  ON tasks(status);

CREATE INDEX IF NOT EXISTS idx_tasks_owner_active
  ON tasks(owner_agent_id, status, updated_at);
"#,
    },
    Migration {
        version: 4,
        name: "external_triggers_current_state",
        sql: r#"
CREATE TABLE IF NOT EXISTS external_triggers (
  external_trigger_id TEXT PRIMARY KEY,
  target_agent_id TEXT NOT NULL,
  trigger_url TEXT,
  token_hash TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  revoked_at TEXT,
  last_delivered_at TEXT,
  delivery_count INTEGER NOT NULL DEFAULT 0,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_external_triggers_agent_status
  ON external_triggers(target_agent_id, status);

CREATE INDEX IF NOT EXISTS idx_external_triggers_token_hash
  ON external_triggers(token_hash);

CREATE UNIQUE INDEX IF NOT EXISTS idx_external_triggers_active_default_agent
  ON external_triggers(target_agent_id)
  WHERE status = 'active';
"#,
    },
    Migration {
        version: 5,
        name: "evidence_indexing_and_audit_sink",
        sql: r#"
CREATE TABLE IF NOT EXISTS messages (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  message_seq INTEGER,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS transcript_entries (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  transcript_seq INTEGER,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tool_executions (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS model_requests (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS model_responses (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS briefs (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS delivery_summaries (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS artifact_metadata (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  message_id TEXT,
  task_id TEXT,
  work_item_id TEXT,
  created_at TEXT NOT NULL,
  kind TEXT NOT NULL,
  content_ref TEXT,
  content_hash TEXT,
  preview TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_messages_agent_turn
  ON messages(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_messages_message
  ON messages(message_id);
CREATE INDEX IF NOT EXISTS idx_messages_seq
  ON messages(message_seq);
CREATE INDEX IF NOT EXISTS idx_messages_task
  ON messages(task_id);
CREATE INDEX IF NOT EXISTS idx_messages_work_item
  ON messages(work_item_id);

CREATE INDEX IF NOT EXISTS idx_transcript_entries_agent_turn
  ON transcript_entries(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_transcript_entries_message
  ON transcript_entries(message_id);
CREATE INDEX IF NOT EXISTS idx_transcript_entries_seq
  ON transcript_entries(transcript_seq);
CREATE INDEX IF NOT EXISTS idx_transcript_entries_task
  ON transcript_entries(task_id);
CREATE INDEX IF NOT EXISTS idx_transcript_entries_work_item
  ON transcript_entries(work_item_id);

CREATE INDEX IF NOT EXISTS idx_tool_executions_agent_turn
  ON tool_executions(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_tool_executions_message
  ON tool_executions(message_id);
CREATE INDEX IF NOT EXISTS idx_tool_executions_task
  ON tool_executions(task_id);
CREATE INDEX IF NOT EXISTS idx_tool_executions_work_item
  ON tool_executions(work_item_id);

CREATE INDEX IF NOT EXISTS idx_model_requests_agent_turn
  ON model_requests(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_model_requests_message
  ON model_requests(message_id);
CREATE INDEX IF NOT EXISTS idx_model_requests_task
  ON model_requests(task_id);
CREATE INDEX IF NOT EXISTS idx_model_requests_work_item
  ON model_requests(work_item_id);

CREATE INDEX IF NOT EXISTS idx_model_responses_agent_turn
  ON model_responses(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_model_responses_message
  ON model_responses(message_id);
CREATE INDEX IF NOT EXISTS idx_model_responses_task
  ON model_responses(task_id);
CREATE INDEX IF NOT EXISTS idx_model_responses_work_item
  ON model_responses(work_item_id);

CREATE INDEX IF NOT EXISTS idx_briefs_agent_turn
  ON briefs(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_briefs_message
  ON briefs(message_id);
CREATE INDEX IF NOT EXISTS idx_briefs_task
  ON briefs(task_id);
CREATE INDEX IF NOT EXISTS idx_briefs_work_item
  ON briefs(work_item_id);

CREATE INDEX IF NOT EXISTS idx_delivery_summaries_agent_turn
  ON delivery_summaries(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_delivery_summaries_message
  ON delivery_summaries(message_id);
CREATE INDEX IF NOT EXISTS idx_delivery_summaries_task
  ON delivery_summaries(task_id);
CREATE INDEX IF NOT EXISTS idx_delivery_summaries_work_item
  ON delivery_summaries(work_item_id);

CREATE INDEX IF NOT EXISTS idx_artifact_metadata_agent_turn
  ON artifact_metadata(agent_id, turn_id);
CREATE INDEX IF NOT EXISTS idx_artifact_metadata_message
  ON artifact_metadata(message_id);
CREATE INDEX IF NOT EXISTS idx_artifact_metadata_task
  ON artifact_metadata(task_id);
CREATE INDEX IF NOT EXISTS idx_artifact_metadata_work_item
  ON artifact_metadata(work_item_id);
"#,
    },
    Migration {
        version: 6,
        name: "scheduler_control_plane_current_state",
        sql: r#"
CREATE TABLE IF NOT EXISTS wait_conditions (
  wait_condition_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  work_item_id TEXT,
  status TEXT NOT NULL,
  kind TEXT NOT NULL,
  source TEXT,
  subject_ref TEXT,
  waiting_for TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  expires_at TEXT,
  resolved_at TEXT,
  cancelled_at TEXT,
  last_turn_id TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS queue_entries (
  message_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  priority TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS timers (
  timer_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  status TEXT NOT NULL,
  summary TEXT,
  created_at TEXT NOT NULL,
  duration_ms INTEGER NOT NULL,
  interval_ms INTEGER,
  repeat INTEGER NOT NULL DEFAULT 0,
  next_fire_at TEXT,
  last_fired_at TEXT,
  fire_count INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_wait_conditions_agent_status
  ON wait_conditions(agent_id, status);

CREATE INDEX IF NOT EXISTS idx_wait_conditions_work_item_status
  ON wait_conditions(work_item_id, status);

CREATE INDEX IF NOT EXISTS idx_wait_conditions_subject
  ON wait_conditions(kind, subject_ref);

CREATE INDEX IF NOT EXISTS idx_queue_entries_agent_status
  ON queue_entries(agent_id, status, updated_at);

CREATE INDEX IF NOT EXISTS idx_timers_agent_status
  ON timers(agent_id, status, next_fire_at);
"#,
    },
    Migration {
        version: 7,
        name: "queue_entries_preserve_lifecycle_history",
        sql: r#"
CREATE TABLE IF NOT EXISTS queue_entries_v2 (
  message_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  priority TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (message_id, status)
);

INSERT OR REPLACE INTO queue_entries_v2 (
  message_id, agent_id, priority, status, created_at, updated_at, payload_json
)
SELECT message_id, agent_id, priority, status, created_at, updated_at, payload_json
FROM queue_entries;

DROP TABLE queue_entries;

ALTER TABLE queue_entries_v2 RENAME TO queue_entries;

CREATE INDEX IF NOT EXISTS idx_queue_entries_agent_status
  ON queue_entries(agent_id, status, updated_at);
"#,
    },
    Migration {
        version: 8,
        name: "turn_records_spine",
        sql: r#"
CREATE TABLE IF NOT EXISTS turn_records (
  turn_id TEXT PRIMARY KEY,
  turn_index INTEGER NOT NULL,
  agent_id TEXT NOT NULL,
  run_id TEXT,
  current_work_item_id TEXT,
  trigger_message_id TEXT,
  terminal_kind TEXT,
  created_at TEXT NOT NULL,
  completed_at TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_turn_records_agent_recent
  ON turn_records(agent_id, turn_index, created_at);

CREATE INDEX IF NOT EXISTS idx_turn_records_work_item
  ON turn_records(current_work_item_id);
"#,
    },
    Migration {
        version: 9,
        name: "agent_workspace_registry_current_state",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_states (
  agent_id TEXT PRIMARY KEY,
  status TEXT NOT NULL,
  turn_index INTEGER NOT NULL DEFAULT 0,
  current_run_id TEXT,
  current_work_item_id TEXT,
  active_workspace_id TEXT,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace_entries (
  workspace_id TEXT PRIMARY KEY,
  workspace_alias TEXT,
  workspace_kind TEXT,
  owner_agent_id TEXT,
  workspace_anchor TEXT NOT NULL,
  repo_name TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace_occupancies (
  occupancy_id TEXT PRIMARY KEY,
  execution_root_id TEXT NOT NULL,
  workspace_id TEXT NOT NULL,
  holder_agent_id TEXT NOT NULL,
  access_mode TEXT NOT NULL,
  acquired_at TEXT NOT NULL,
  released_at TEXT,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_identities (
  agent_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  visibility TEXT NOT NULL,
  ownership TEXT,
  profile_preset TEXT,
  status TEXT NOT NULL,
  parent_agent_id TEXT,
  lineage_parent_agent_id TEXT,
  delegated_from_task_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  archived_at TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_states_status
  ON agent_states(status);

CREATE INDEX IF NOT EXISTS idx_workspace_entries_anchor
  ON workspace_entries(workspace_anchor);

CREATE INDEX IF NOT EXISTS idx_workspace_occupancies_root_active
  ON workspace_occupancies(execution_root_id, released_at);

CREATE INDEX IF NOT EXISTS idx_workspace_occupancies_holder
  ON workspace_occupancies(holder_agent_id);

CREATE INDEX IF NOT EXISTS idx_agent_identities_status
  ON agent_identities(status);
"#,
    },
    Migration {
        version: 10,
        name: "audit_events_agent_seq_index",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_audit_events_agent_seq_created
  ON audit_events(agent_id, event_seq, created_at);
"#,
    },
    Migration {
        version: 11,
        name: "memory_episode_delegation_domains",
        sql: r#"
CREATE TABLE IF NOT EXISTS work_item_delegations (
  delegation_id TEXT PRIMARY KEY,
  parent_agent_id TEXT NOT NULL,
  parent_work_item_id TEXT NOT NULL,
  child_agent_id TEXT NOT NULL,
  child_work_item_id TEXT NOT NULL,
  state TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS context_episode_anchors (
  episode_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  workspace_id TEXT NOT NULL,
  work_item_id TEXT,
  boundary_reason TEXT NOT NULL,
  start_turn_index INTEGER NOT NULL,
  end_turn_index INTEGER NOT NULL,
  started_at TEXT NOT NULL,
  ended_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_work_item_delegations_parent
  ON work_item_delegations(parent_agent_id, parent_work_item_id);
CREATE INDEX IF NOT EXISTS idx_work_item_delegations_child
  ON work_item_delegations(child_agent_id, child_work_item_id);
CREATE INDEX IF NOT EXISTS idx_work_item_delegations_state
  ON work_item_delegations(state);
CREATE INDEX IF NOT EXISTS idx_context_episode_anchors_agent_turn
  ON context_episode_anchors(agent_id, end_turn_index);
CREATE INDEX IF NOT EXISTS idx_context_episode_anchors_work_item
  ON context_episode_anchors(work_item_id);
"#,
    },
    Migration {
        version: 12,
        name: "work_item_continuation_stack",
        sql: r#"
CREATE TABLE IF NOT EXISTS work_item_continuations (
  continuation_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  suspended_work_item_id TEXT NOT NULL,
  active_work_item_id TEXT NOT NULL,
  return_policy TEXT NOT NULL,
  state TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  resolved_at TEXT,
  cancelled_at TEXT,
  resolution_reason TEXT,
  last_turn_id TEXT,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_work_item_continuations_agent_state
  ON work_item_continuations(agent_id, state);
CREATE INDEX IF NOT EXISTS idx_work_item_continuations_suspended
  ON work_item_continuations(agent_id, suspended_work_item_id, state);
CREATE INDEX IF NOT EXISTS idx_work_item_continuations_active
  ON work_item_continuations(agent_id, active_work_item_id, state);
"#,
    },
    Migration {
        version: 13,
        name: "context_episode_anchors_table",
        sql: r#"
DROP INDEX IF EXISTS idx_context_episodes_agent_turn;
DROP INDEX IF EXISTS idx_context_episodes_work_item;
DROP TABLE IF EXISTS context_episodes;
DELETE FROM storage_domains WHERE domain = 'context_episodes';

CREATE TABLE IF NOT EXISTS context_episode_anchors (
  episode_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  workspace_id TEXT NOT NULL,
  work_item_id TEXT,
  boundary_reason TEXT NOT NULL,
  start_turn_index INTEGER NOT NULL,
  end_turn_index INTEGER NOT NULL,
  started_at TEXT NOT NULL,
  ended_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_context_episode_anchors_agent_turn
  ON context_episode_anchors(agent_id, end_turn_index);
CREATE INDEX IF NOT EXISTS idx_context_episode_anchors_work_item
  ON context_episode_anchors(work_item_id);
"#,
    },
    Migration {
        version: 14,
        name: "drop_working_memory_deltas",
        sql: r#"
DROP INDEX IF EXISTS idx_working_memory_deltas_revision;
DROP TABLE IF EXISTS working_memory_deltas;
DELETE FROM storage_domains WHERE domain = 'working_memory_deltas';
"#,
    },
    Migration {
        version: 15,
        name: "message_search_index",
        sql: r#"
-- Deprecated before release. HTTP and tool search now use memory v2.
SELECT 1;
"#,
    },
    Migration {
        version: 16,
        name: "wait_conditions_payload_columns",
        sql: r#"
-- Columns are added conditionally in backfill_wait_condition_payload_columns
-- to support test databases that may not have wait_conditions table
SELECT 1;
"#,
    },
    Migration {
        version: 17,
        name: "work_items_recheck_columns",
        sql: r#"
-- Columns are added conditionally in backfill_work_item_recheck_columns
-- to support databases that may already have them
SELECT 1;
"#,
    },
    Migration {
        version: 18,
        name: "queue_entries_current_view",
        sql: r#"
CREATE TABLE IF NOT EXISTS queue_entries (
  message_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  priority TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (message_id, status)
);

CREATE TABLE IF NOT EXISTS queue_entries_current (
  message_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  priority TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

INSERT OR REPLACE INTO queue_entries_current (
  message_id, agent_id, priority, status, created_at, updated_at, payload_json
)
SELECT q.message_id, q.agent_id, q.priority, q.status, q.created_at, q.updated_at, q.payload_json
FROM queue_entries AS q
WHERE NOT EXISTS (
  SELECT 1
  FROM queue_entries AS newer
  WHERE newer.message_id = q.message_id
    AND (
      newer.updated_at > q.updated_at
      OR (
        newer.updated_at = q.updated_at
        AND newer.rowid > q.rowid
      )
    )
);

DROP TABLE queue_entries;

ALTER TABLE queue_entries_current RENAME TO queue_entries;

CREATE INDEX IF NOT EXISTS idx_queue_entries_agent_status
  ON queue_entries(agent_id, status, updated_at);
"#,
    },
    Migration {
        version: 19,
        name: "runtime_index_outbox",
        sql: r#"
CREATE TABLE IF NOT EXISTS runtime_index_outbox (
  change_seq INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id TEXT NOT NULL,
  source_kind TEXT NOT NULL,
  source_id TEXT NOT NULL,
  source_ref TEXT NOT NULL,
  operation TEXT NOT NULL,
  source_updated_at TEXT,
  reason TEXT,
  created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_runtime_index_outbox_agent_seq
  ON runtime_index_outbox(agent_id, change_seq);

CREATE INDEX IF NOT EXISTS idx_runtime_index_outbox_source
  ON runtime_index_outbox(source_kind, source_id);
"#,
    },
    Migration {
        version: 20,
        name: "drop_message_search_index",
        sql: r#"
DROP TABLE IF EXISTS message_search_index;
"#,
    },
    Migration {
        version: 21,
        name: "workspace_id_aliases",
        sql: r#"
CREATE TABLE IF NOT EXISTS workspace_id_aliases (
  old_workspace_id TEXT PRIMARY KEY,
  new_workspace_id TEXT NOT NULL,
  created_at TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 22,
        name: "operator_domains",
        sql: r#"
CREATE TABLE IF NOT EXISTS operator_notifications (
  notification_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (notification_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_operator_notifications_agent_created
  ON operator_notifications(agent_id, created_at DESC);

CREATE TABLE IF NOT EXISTS operator_transport_bindings (
  binding_id TEXT PRIMARY KEY,
  target_agent_id TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_operator_transport_bindings_agent_status
  ON operator_transport_bindings(target_agent_id, status);

CREATE TABLE IF NOT EXISTS operator_delivery_records (
  delivery_intent_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_operator_delivery_records_agent_created
  ON operator_delivery_records(agent_id, created_at DESC);
"#,
    },
    Migration {
        version: 23,
        name: "agent_template_remote_source_syncs",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_template_remote_source_syncs (
  source_id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  url TEXT NOT NULL,
  requested_ref TEXT,
  enabled INTEGER NOT NULL,
  status TEXT NOT NULL,
  last_synced_at TEXT,
  resolved_ref TEXT,
  resolved_revision TEXT,
  catalog_json TEXT NOT NULL,
  diagnostics_json TEXT NOT NULL,
  error TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_template_remote_source_syncs_status
  ON agent_template_remote_source_syncs(status);
"#,
    },
    Migration {
        version: 24,
        name: "execution_root_entries",
        sql: r#"
CREATE TABLE IF NOT EXISTS execution_root_entries (
  execution_root_id TEXT PRIMARY KEY,
  workspace_id       TEXT NOT NULL,
  filesystem_path    TEXT NOT NULL,
  root_kind          TEXT NOT NULL,
  created_at         TEXT NOT NULL,
  removed_at         TEXT,
  payload_json       TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_execution_root_entries_workspace
  ON execution_root_entries(workspace_id);
"#,
    },
    Migration {
        version: 25,
        name: "drop_workspace_id_aliases",
        sql: r#"
DROP TABLE IF EXISTS workspace_id_aliases;
"#,
    },
    Migration {
        version: 26,
        name: "strict_runtime_sequences",
        sql: r#"
CREATE TABLE IF NOT EXISTS runtime_sequences (
  domain TEXT NOT NULL,
  scope_key TEXT NOT NULL,
  last_value INTEGER NOT NULL,
  PRIMARY KEY (domain, scope_key)
);
"#,
    },
    Migration {
        version: 27,
        name: "canonical_work_item_focus",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_agent_states_current_work_item
  ON agent_states(current_work_item_id);

DROP INDEX IF EXISTS idx_work_items_current_focus;

CREATE TRIGGER IF NOT EXISTS trg_agent_states_focus_insert
BEFORE INSERT ON agent_states
WHEN NEW.current_work_item_id IS NOT NULL
BEGIN
  SELECT CASE WHEN NOT EXISTS (
    SELECT 1
    FROM work_items
    WHERE work_item_id = NEW.current_work_item_id
      AND agent_id = NEW.agent_id
      AND state = 'open'
  ) THEN RAISE(ABORT, 'current WorkItem focus must reference an owned open WorkItem') END;
END;

CREATE TRIGGER IF NOT EXISTS trg_agent_states_focus_update
BEFORE UPDATE OF current_work_item_id ON agent_states
WHEN NEW.current_work_item_id IS NOT NULL
BEGIN
  SELECT CASE WHEN NOT EXISTS (
    SELECT 1
    FROM work_items
    WHERE work_item_id = NEW.current_work_item_id
      AND agent_id = NEW.agent_id
      AND state = 'open'
  ) THEN RAISE(ABORT, 'current WorkItem focus must reference an owned open WorkItem') END;
END;

CREATE TRIGGER IF NOT EXISTS trg_work_items_preserve_focused_target
BEFORE UPDATE OF agent_id, state ON work_items
WHEN EXISTS (
  SELECT 1
  FROM agent_states
  WHERE current_work_item_id = OLD.work_item_id
    AND (agent_id != NEW.agent_id OR NEW.state != 'open')
)
BEGIN
  SELECT RAISE(ABORT, 'focused WorkItem must remain owned and open');
END;

CREATE TRIGGER IF NOT EXISTS trg_work_items_preserve_focused_delete
BEFORE DELETE ON work_items
WHEN EXISTS (
  SELECT 1
  FROM agent_states
  WHERE current_work_item_id = OLD.work_item_id
)
BEGIN
  SELECT RAISE(ABORT, 'focused WorkItem cannot be deleted');
END;
"#,
    },
    Migration {
        version: 28,
        name: "drop_work_item_readiness",
        sql: r#"
DROP INDEX IF EXISTS idx_work_items_readiness;
"#,
    },
    Migration {
        version: 29,
        name: "runtime_metadata",
        sql: r#"
CREATE TABLE IF NOT EXISTS runtime_metadata (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 30,
        name: "runtime_retention_created_at_indexes",
        sql: "",
    },
    Migration {
        version: 31,
        name: "scheduler_protocol_canonical_facts",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_work_demands (
  agent_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  metadata_revision INTEGER NOT NULL CHECK (metadata_revision >= 0),
  scheduling_generation INTEGER NOT NULL CHECK (scheduling_generation >= 0),
  status TEXT NOT NULL CHECK (
    status IN ('runnable', 'waiting', 'needs_settlement', 'paused', 'terminal')
  ),
  status_reference_id TEXT,
  capabilities_json TEXT NOT NULL,
  locks_json TEXT NOT NULL,
  locality TEXT NOT NULL,
  cost_class TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, work_item_id),
  CHECK (
    (status IN ('runnable', 'terminal') AND status_reference_id IS NULL)
    OR (status IN ('waiting', 'needs_settlement', 'paused') AND status_reference_id IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_activation_authorities (
  agent_id TEXT NOT NULL,
  authority_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  expected_scheduling_generation INTEGER NOT NULL CHECK (expected_scheduling_generation >= 0),
  expected_dispatch_revision INTEGER NOT NULL CHECK (expected_dispatch_revision >= 0),
  consumed_by_activation_id TEXT,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, authority_id),
  UNIQUE (agent_id, activation_id),
  UNIQUE (
    agent_id,
    authority_id,
    activation_id,
    work_item_id,
    expected_scheduling_generation
  ),
  FOREIGN KEY (agent_id, work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  FOREIGN KEY (agent_id, consumed_by_activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id),
  CHECK (
    consumed_by_activation_id IS NULL
    OR consumed_by_activation_id = activation_id
  )
);

CREATE TABLE IF NOT EXISTS scheduler_activations (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  authority_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  admitted_generation INTEGER NOT NULL CHECK (admitted_generation >= 0),
  admission_kind TEXT NOT NULL CHECK (
    admission_kind IN ('scheduling', 'wait_resume', 'settlement_recovery')
  ),
  recovery_for_activation_id TEXT,
  wait_id TEXT,
  wait_generation INTEGER CHECK (wait_generation IS NULL OR wait_generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN (
      'admitted',
      'running',
      'settled',
      'interrupted',
      'cancelled',
      'settlement_missing'
    )
  ),
  idempotency_key TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, authority_id),
  UNIQUE (agent_id, idempotency_key),
  UNIQUE (agent_id, activation_id, work_item_id, admitted_generation),
  FOREIGN KEY (
    agent_id,
    authority_id,
    activation_id,
    work_item_id,
    admitted_generation
  ) REFERENCES scheduler_activation_authorities(
    agent_id,
    authority_id,
    activation_id,
    work_item_id,
    expected_scheduling_generation
  ),
  FOREIGN KEY (agent_id, work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  FOREIGN KEY (agent_id, recovery_for_activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id),
  FOREIGN KEY (agent_id, wait_id, wait_generation)
    REFERENCES scheduler_wait_generations(agent_id, wait_id, generation),
  CHECK (
    (admission_kind = 'scheduling'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL)
    OR (admission_kind = 'wait_resume'
      AND recovery_for_activation_id IS NULL
      AND wait_id IS NOT NULL
      AND wait_generation IS NOT NULL)
    OR (admission_kind = 'settlement_recovery'
      AND recovery_for_activation_id IS NOT NULL
      AND wait_id IS NULL
      AND wait_generation IS NULL)
  )
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_scheduler_activations_ordinary_admission_fence
  ON scheduler_activations(agent_id, work_item_id, admitted_generation)
  WHERE admission_kind IN ('scheduling', 'wait_resume');

CREATE UNIQUE INDEX IF NOT EXISTS idx_scheduler_activations_recovery_admission_fence
  ON scheduler_activations(
    agent_id,
    work_item_id,
    admitted_generation,
    recovery_for_activation_id
  )
  WHERE admission_kind = 'settlement_recovery';

CREATE TABLE IF NOT EXISTS scheduler_waits (
  agent_id TEXT NOT NULL,
  wait_id TEXT NOT NULL,
  owner_work_item_id TEXT NOT NULL,
  current_generation INTEGER NOT NULL CHECK (current_generation >= 0),
  payload_json TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, wait_id),
  FOREIGN KEY (agent_id, owner_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id)
);

CREATE TABLE IF NOT EXISTS scheduler_wait_generations (
  agent_id TEXT NOT NULL,
  wait_id TEXT NOT NULL,
  generation INTEGER NOT NULL CHECK (generation >= 0),
  owner_work_item_id TEXT NOT NULL,
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN ('active', 'triggered', 'consumed', 'resolved')
  ),
  trigger_id TEXT,
  trigger_generation INTEGER CHECK (trigger_generation IS NULL OR trigger_generation >= 0),
  consuming_activation_id TEXT,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, wait_id, generation),
  FOREIGN KEY (agent_id, wait_id)
    REFERENCES scheduler_waits(agent_id, wait_id),
  FOREIGN KEY (agent_id, owner_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  FOREIGN KEY (agent_id, consuming_activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id),
  CHECK (
    (trigger_id IS NULL AND trigger_generation IS NULL)
    OR (trigger_id IS NOT NULL AND trigger_generation IS NOT NULL)
  ),
  CHECK (
    (lifecycle_state IN ('active', 'triggered', 'resolved')
      AND consuming_activation_id IS NULL)
    OR (lifecycle_state = 'consumed' AND consuming_activation_id IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_agent_slots (
  agent_id TEXT PRIMARY KEY,
  slot_kind TEXT NOT NULL CHECK (slot_kind IN ('idle', 'running')),
  activation_id TEXT,
  work_item_id TEXT,
  admitted_generation INTEGER CHECK (admitted_generation IS NULL OR admitted_generation >= 0),
  recovery_for_activation_id TEXT,
  updated_at TEXT NOT NULL,
  FOREIGN KEY (agent_id, activation_id, work_item_id, admitted_generation)
    REFERENCES scheduler_activations(
      agent_id,
      activation_id,
      work_item_id,
      admitted_generation
    ),
  FOREIGN KEY (agent_id, recovery_for_activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id),
  CHECK (
    (slot_kind = 'idle'
      AND activation_id IS NULL
      AND work_item_id IS NULL
      AND admitted_generation IS NULL
      AND recovery_for_activation_id IS NULL)
    OR (slot_kind = 'running'
      AND activation_id IS NOT NULL
      AND work_item_id IS NOT NULL
      AND admitted_generation IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_agent_dispatch (
  agent_id TEXT PRIMARY KEY,
  dispatch_kind TEXT NOT NULL CHECK (dispatch_kind IN ('open', 'awaiting')),
  wait_id TEXT,
  wait_generation INTEGER CHECK (wait_generation IS NULL OR wait_generation >= 0),
  dispatch_revision INTEGER NOT NULL CHECK (dispatch_revision >= 0),
  updated_at TEXT NOT NULL,
  FOREIGN KEY (agent_id, wait_id, wait_generation)
    REFERENCES scheduler_wait_generations(agent_id, wait_id, generation),
  CHECK (
    (dispatch_kind = 'open' AND wait_id IS NULL AND wait_generation IS NULL)
    OR (dispatch_kind = 'awaiting' AND wait_id IS NOT NULL AND wait_generation IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_agent_focus (
  agent_id TEXT PRIMARY KEY,
  focused_work_item_id TEXT,
  focus_revision INTEGER NOT NULL CHECK (focus_revision >= 0),
  updated_at TEXT NOT NULL,
  FOREIGN KEY (agent_id, focused_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id)
);

CREATE TRIGGER IF NOT EXISTS trg_scheduler_agent_focus_insert
BEFORE INSERT ON scheduler_agent_focus
WHEN NEW.focused_work_item_id IS NOT NULL
BEGIN
  SELECT CASE WHEN NOT EXISTS (
    SELECT 1
    FROM scheduler_work_demands
    WHERE agent_id = NEW.agent_id
      AND work_item_id = NEW.focused_work_item_id
      AND status != 'terminal'
  ) THEN RAISE(ABORT, 'scheduler focus must reference an owned open WorkItem demand') END;
END;

CREATE TRIGGER IF NOT EXISTS trg_scheduler_agent_focus_update
BEFORE UPDATE OF focused_work_item_id ON scheduler_agent_focus
WHEN NEW.focused_work_item_id IS NOT NULL
BEGIN
  SELECT CASE WHEN NOT EXISTS (
    SELECT 1
    FROM scheduler_work_demands
    WHERE agent_id = NEW.agent_id
      AND work_item_id = NEW.focused_work_item_id
      AND status != 'terminal'
  ) THEN RAISE(ABORT, 'scheduler focus must reference an owned open WorkItem demand') END;
END;

CREATE TRIGGER IF NOT EXISTS trg_scheduler_work_demands_preserve_focus
BEFORE UPDATE OF status ON scheduler_work_demands
WHEN NEW.status = 'terminal' AND EXISTS (
  SELECT 1
  FROM scheduler_agent_focus
  WHERE agent_id = OLD.agent_id
    AND focused_work_item_id = OLD.work_item_id
)
BEGIN
  SELECT RAISE(ABORT, 'focused scheduler WorkItem demand must remain open');
END;

CREATE TRIGGER IF NOT EXISTS trg_scheduler_work_demands_preserve_focus_delete
BEFORE DELETE ON scheduler_work_demands
WHEN EXISTS (
  SELECT 1
  FROM scheduler_agent_focus
  WHERE agent_id = OLD.agent_id
    AND focused_work_item_id = OLD.work_item_id
)
BEGIN
  SELECT RAISE(ABORT, 'focused scheduler WorkItem demand cannot be deleted');
END;

CREATE TABLE IF NOT EXISTS scheduler_activation_settlements (
  agent_id TEXT NOT NULL,
  settlement_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, settlement_id),
  UNIQUE (agent_id, activation_id),
  FOREIGN KEY (agent_id, activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id)
);

CREATE TABLE IF NOT EXISTS scheduler_missing_settlements (
  agent_id TEXT NOT NULL,
  missing_settlement_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, missing_settlement_id),
  UNIQUE (agent_id, activation_id),
  FOREIGN KEY (agent_id, activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id)
);

CREATE TABLE IF NOT EXISTS scheduler_continuation_admissions (
  agent_id TEXT NOT NULL,
  admission_id TEXT NOT NULL,
  settlement_id TEXT NOT NULL,
  completed_work_item_id TEXT NOT NULL,
  caller_work_item_id TEXT NOT NULL,
  expected_caller_generation INTEGER NOT NULL CHECK (expected_caller_generation >= 0),
  admitted_caller_generation INTEGER NOT NULL CHECK (admitted_caller_generation >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, admission_id),
  UNIQUE (agent_id, settlement_id),
  FOREIGN KEY (agent_id, settlement_id)
    REFERENCES scheduler_activation_settlements(agent_id, settlement_id),
  FOREIGN KEY (agent_id, completed_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  FOREIGN KEY (agent_id, caller_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id)
);

CREATE TABLE IF NOT EXISTS scheduler_protocol_command_results (
  agent_id TEXT NOT NULL,
  command_kind TEXT NOT NULL,
  command_identity TEXT NOT NULL,
  canonical_schema_version INTEGER NOT NULL CHECK (canonical_schema_version > 0),
  payload_hash TEXT NOT NULL,
  decision TEXT NOT NULL,
  conflict_kind TEXT,
  conflict_code TEXT,
  result_references_json TEXT NOT NULL,
  pre_state_fence_json TEXT NOT NULL,
  post_state_fence_json TEXT NOT NULL,
  outcome_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, command_kind, command_identity),
  CHECK (
    (conflict_kind IS NULL AND conflict_code IS NULL)
    OR (conflict_kind IS NOT NULL AND conflict_code IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_protocol_command_conflict_attempts (
  conflict_attempt_id INTEGER PRIMARY KEY AUTOINCREMENT,
  partition_kind TEXT NOT NULL CHECK (
    partition_kind IN ('agent', 'global_rollout')
  ),
  partition_key TEXT NOT NULL,
  command_kind TEXT NOT NULL,
  command_identity TEXT NOT NULL,
  canonical_schema_version INTEGER NOT NULL CHECK (canonical_schema_version > 0),
  existing_payload_hash TEXT NOT NULL,
  incoming_payload_hash TEXT NOT NULL,
  conflict_kind TEXT NOT NULL,
  conflict_code TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scheduler_protocol_migrations (
  agent_id TEXT NOT NULL,
  migration_identity TEXT NOT NULL,
  migration_version INTEGER NOT NULL CHECK (migration_version > 0),
  source_kind TEXT NOT NULL,
  source_id TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  provenance_json TEXT NOT NULL,
  decision TEXT NOT NULL,
  rejection_kind TEXT,
  rejection_code TEXT,
  imported_fact_references_json TEXT NOT NULL,
  outcome_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, migration_identity),
  UNIQUE (agent_id, source_kind, source_id),
  CHECK (
    (rejection_kind IS NULL AND rejection_code IS NULL)
    OR (rejection_kind IS NOT NULL AND rejection_code IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_protocol_config (
  config_id INTEGER PRIMARY KEY CHECK (config_id = 1),
  protocol_mode TEXT NOT NULL CHECK (
    protocol_mode IN ('legacy', 'shadow', 'authoritative')
  ),
  config_revision INTEGER NOT NULL CHECK (config_revision >= 0),
  latest_preflight_revision INTEGER NOT NULL CHECK (latest_preflight_revision >= 0),
  updated_at TEXT NOT NULL
);

INSERT OR IGNORE INTO scheduler_protocol_config (
  config_id, protocol_mode, config_revision, latest_preflight_revision, updated_at
) VALUES (1, 'legacy', 0, 0, CURRENT_TIMESTAMP);

CREATE TABLE IF NOT EXISTS scheduler_rollout_command_results (
  command_kind TEXT NOT NULL,
  command_identity TEXT NOT NULL,
  canonical_schema_version INTEGER NOT NULL CHECK (canonical_schema_version > 0),
  payload_hash TEXT NOT NULL,
  decision TEXT NOT NULL,
  conflict_kind TEXT,
  conflict_code TEXT,
  result_references_json TEXT NOT NULL,
  pre_state_fence_json TEXT NOT NULL,
  post_state_fence_json TEXT NOT NULL,
  outcome_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (command_kind, command_identity),
  CHECK (
    (conflict_kind IS NULL AND conflict_code IS NULL)
    OR (conflict_kind IS NOT NULL AND conflict_code IS NOT NULL)
  )
);

CREATE TABLE IF NOT EXISTS scheduler_rollout_preflights (
  preflight_revision INTEGER PRIMARY KEY CHECK (preflight_revision >= 0),
  manifest_revision INTEGER NOT NULL CHECK (manifest_revision >= 0),
  state TEXT NOT NULL CHECK (state IN ('open', 'completed', 'consumed')),
  manifest_json TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scheduler_rollout_manifests (
  manifest_revision INTEGER PRIMARY KEY CHECK (manifest_revision >= 0),
  preflight_revision INTEGER NOT NULL,
  payload_json TEXT NOT NULL,
  installed_at TEXT NOT NULL,
  FOREIGN KEY (preflight_revision)
    REFERENCES scheduler_rollout_preflights(preflight_revision)
);

CREATE TABLE IF NOT EXISTS scheduler_scenario_authorities (
  scenario_class TEXT PRIMARY KEY,
  mode TEXT NOT NULL CHECK (mode IN ('off', 'shadow', 'authoritative')),
  rollback_target TEXT NOT NULL CHECK (rollback_target IN ('off', 'shadow')),
  manifest_revision INTEGER,
  preflight_revision INTEGER,
  updated_at TEXT NOT NULL,
  FOREIGN KEY (manifest_revision)
    REFERENCES scheduler_rollout_manifests(manifest_revision),
  FOREIGN KEY (preflight_revision)
    REFERENCES scheduler_rollout_preflights(preflight_revision)
);

CREATE TABLE IF NOT EXISTS scheduler_scenario_hard_blockers (
  scenario_class TEXT NOT NULL,
  blocker_code TEXT NOT NULL,
  config_revision INTEGER NOT NULL CHECK (config_revision >= 0),
  manifest_revision INTEGER NOT NULL,
  preflight_revision INTEGER NOT NULL,
  trigger_kind TEXT NOT NULL,
  action_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (
    scenario_class,
    blocker_code,
    config_revision,
    manifest_revision,
    preflight_revision
  ),
  FOREIGN KEY (manifest_revision)
    REFERENCES scheduler_rollout_manifests(manifest_revision),
  FOREIGN KEY (preflight_revision)
    REFERENCES scheduler_rollout_preflights(preflight_revision)
);

CREATE INDEX IF NOT EXISTS idx_scheduler_work_demands_status
  ON scheduler_work_demands(agent_id, status, scheduling_generation);

CREATE INDEX IF NOT EXISTS idx_scheduler_wait_generations_state
  ON scheduler_wait_generations(agent_id, lifecycle_state);

CREATE INDEX IF NOT EXISTS idx_scheduler_activations_state
  ON scheduler_activations(agent_id, lifecycle_state);

CREATE INDEX IF NOT EXISTS idx_scheduler_command_results_created
  ON scheduler_protocol_command_results(agent_id, created_at);

CREATE INDEX IF NOT EXISTS idx_scheduler_command_conflict_attempts_identity
  ON scheduler_protocol_command_conflict_attempts(
    partition_kind,
    partition_key,
    command_kind,
    command_identity,
    conflict_attempt_id
  );

CREATE INDEX IF NOT EXISTS idx_scheduler_rollout_command_results_created
  ON scheduler_rollout_command_results(created_at);

CREATE INDEX IF NOT EXISTS idx_scheduler_migrations_created
  ON scheduler_protocol_migrations(agent_id, created_at);
"#,
    },
    Migration {
        version: 32,
        name: "scheduler_shadow_comparisons",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_shadow_comparisons (
  agent_id TEXT NOT NULL,
  scenario_class TEXT NOT NULL,
  comparison_identity TEXT NOT NULL,
  canonical_schema_version INTEGER NOT NULL CHECK (canonical_schema_version > 0),
  payload_hash TEXT NOT NULL,
  boundary TEXT NOT NULL,
  input_identity TEXT NOT NULL,
  authority_mode TEXT NOT NULL CHECK (
    authority_mode IN ('shadow', 'authoritative')
  ),
  legacy_observation_json TEXT NOT NULL,
  shadow_candidate_json TEXT NOT NULL,
  comparison_outcome TEXT NOT NULL CHECK (
    comparison_outcome IN ('matched', 'diverged')
  ),
  divergence_code TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, scenario_class, comparison_identity),
  CHECK (
    (comparison_outcome = 'matched' AND divergence_code IS NULL)
    OR (comparison_outcome = 'diverged' AND divergence_code IS NOT NULL)
  )
);

CREATE INDEX IF NOT EXISTS idx_scheduler_shadow_comparisons_scenario
  ON scheduler_shadow_comparisons(
    scenario_class,
    authority_mode,
    created_at
  );
"#,
    },
    Migration {
        version: 33,
        name: "scheduler_semantic_shadow_decisions",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_semantic_shadow_decisions (
  agent_id TEXT NOT NULL,
  source_id TEXT NOT NULL,
  contract_revision INTEGER NOT NULL CHECK (contract_revision > 0),
  payload_hash TEXT NOT NULL,
  authority_mode TEXT NOT NULL CHECK (authority_mode = 'shadow'),
  input_json TEXT NOT NULL,
  provider_json TEXT NOT NULL,
  response_json TEXT NOT NULL,
  policy_json TEXT NOT NULL,
  resolution_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, source_id)
);

CREATE INDEX IF NOT EXISTS idx_scheduler_semantic_shadow_decisions_created
  ON scheduler_semantic_shadow_decisions(agent_id, created_at);
"#,
    },
    Migration {
        version: 34,
        name: "scheduler_activation_source_fences_and_inputs",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_activation_sources (
  agent_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  source_kind TEXT NOT NULL CHECK (
    source_kind IN ('task_rejoin', 'operator_input')
  ),
  source_identity TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, activation_id),
  UNIQUE (agent_id, source_kind, source_identity),
  FOREIGN KEY (agent_id, activation_id)
    REFERENCES scheduler_activations(agent_id, activation_id)
);

CREATE TABLE IF NOT EXISTS scheduler_activation_inputs (
  agent_id TEXT NOT NULL,
  attachment_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  expected_scheduling_generation INTEGER NOT NULL CHECK (
    expected_scheduling_generation > 0
  ),
  expected_dispatch_revision INTEGER NOT NULL CHECK (
    expected_dispatch_revision >= 0
  ),
  message_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  boundary TEXT NOT NULL,
  round INTEGER NOT NULL CHECK (round >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, attachment_id),
  UNIQUE (agent_id, message_id),
  FOREIGN KEY (
    agent_id,
    activation_id,
    work_item_id,
    expected_scheduling_generation
  ) REFERENCES scheduler_activations(
    agent_id,
    activation_id,
    work_item_id,
    admitted_generation
  )
);

CREATE INDEX IF NOT EXISTS idx_scheduler_activation_inputs_activation
  ON scheduler_activation_inputs(agent_id, activation_id, round);
"#,
    },
    Migration {
        version: 35,
        name: "agent_deletion_jobs",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_deletion_jobs (
  deletion_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL,
  phase TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  payload_json TEXT NOT NULL,
  FOREIGN KEY (agent_id) REFERENCES agent_identities(agent_id)
);

CREATE INDEX IF NOT EXISTS idx_agent_deletion_jobs_status_updated
  ON agent_deletion_jobs(status, updated_at);
"#,
    },
    Migration {
        version: 36,
        name: "scheduler_targeted_yield_continuations",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_yield_continuations (
  agent_id TEXT NOT NULL,
  continuation_id TEXT NOT NULL,
  source_work_item_id TEXT NOT NULL,
  source_generation INTEGER NOT NULL CHECK (source_generation >= 0),
  target_work_item_id TEXT NOT NULL,
  target_generation INTEGER NOT NULL CHECK (target_generation >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, continuation_id),
  UNIQUE (agent_id, source_work_item_id),
  FOREIGN KEY (agent_id, source_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  FOREIGN KEY (agent_id, target_work_item_id)
    REFERENCES scheduler_work_demands(agent_id, work_item_id),
  CHECK (source_work_item_id != target_work_item_id)
);
"#,
    },
    Migration {
        version: 37,
        name: "scheduler_lifecycle_owners",
        sql: "",
    },
    Migration {
        version: 38,
        name: "scheduler_activation_input_owners",
        sql: r#"
ALTER TABLE scheduler_activation_inputs
  RENAME TO scheduler_activation_inputs_v37;

CREATE TABLE scheduler_activation_inputs (
  agent_id TEXT NOT NULL,
  attachment_id TEXT NOT NULL,
  activation_id TEXT NOT NULL,
  owner_kind TEXT NOT NULL CHECK (owner_kind IN ('work_item', 'agent_lifecycle')),
  owner_id TEXT NOT NULL,
  expected_admitted_generation INTEGER NOT NULL CHECK (
    expected_admitted_generation > 0
  ),
  expected_dispatch_revision INTEGER NOT NULL CHECK (
    expected_dispatch_revision >= 0
  ),
  message_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  boundary TEXT NOT NULL,
  round INTEGER NOT NULL CHECK (round >= 0),
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, attachment_id),
  UNIQUE (agent_id, message_id)
);

INSERT INTO scheduler_activation_inputs
SELECT
  agent_id,
  attachment_id,
  activation_id,
  'work_item',
  work_item_id,
  expected_scheduling_generation,
  expected_dispatch_revision,
  message_id,
  turn_id,
  boundary,
  round,
  json_set(
    json_remove(
      payload_json,
      '$.work_item_id',
      '$.expected_scheduling_generation'
    ),
    '$.owner',
    json_object('kind', 'work_item', 'work_item_id', work_item_id),
    '$.expected_admitted_generation',
    expected_scheduling_generation
  ),
  created_at
FROM scheduler_activation_inputs_v37;

DROP TABLE scheduler_activation_inputs_v37;

CREATE INDEX idx_scheduler_activation_inputs_activation
  ON scheduler_activation_inputs(agent_id, activation_id, round);

UPDATE scheduler_scenario_authorities
SET
  mode = 'shadow',
  manifest_revision = NULL,
  preflight_revision = NULL
WHERE scenario_class = 'operator_interjection'
  AND mode = 'authoritative'
  AND (
    SELECT COUNT(*)
    FROM scheduler_scenario_authorities
    WHERE scenario_class IN (
      'work_item_autonomous_continuation',
      'exact_task_rejoin',
      'exact_wait_resume',
      'explicitly_bound_operator_input',
      'settlement'
    )
      AND mode = 'authoritative'
  ) < 5;
"#,
    },
    Migration {
        version: 39,
        name: "normalize_scheduler_authority",
        sql: r#"
UPDATE scheduler_protocol_config
SET
  protocol_mode = 'authoritative',
  config_revision = config_revision + 1,
  updated_at = CURRENT_TIMESTAMP
WHERE config_id = 1
  AND protocol_mode != 'authoritative';

UPDATE scheduler_scenario_authorities
SET
  mode = 'authoritative',
  updated_at = CURRENT_TIMESTAMP
WHERE mode != 'authoritative';
"#,
    },
    Migration {
        version: 40,
        name: "retire_scheduler_rollout_authority",
        sql: r#"
CREATE TABLE IF NOT EXISTS scheduler_rollout_retirement (
  retirement_id INTEGER PRIMARY KEY CHECK (retirement_id = 1),
  retired_schema_revision INTEGER NOT NULL CHECK (retired_schema_revision > 0),
  reason TEXT NOT NULL,
  retired_at TEXT NOT NULL
);

INSERT OR IGNORE INTO scheduler_rollout_retirement (
  retirement_id,
  retired_schema_revision,
  reason,
  retired_at
) VALUES (
  1,
  40,
  'production scheduler authority no longer reads rollout metadata',
  CURRENT_TIMESTAMP
);
"#,
    },
    Migration {
        version: 41,
        name: "execution_protocol_authority",
        sql: r#"
CREATE TABLE IF NOT EXISTS execution_protocol_partitions (
  agent_id TEXT PRIMARY KEY,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS execution_protocol_work_items (
  agent_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  source_revision INTEGER NOT NULL CHECK (source_revision > 0),
  generation INTEGER NOT NULL CHECK (generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN (
      'runnable', 'in_flight', 'waiting', 'paused', 'needs_repair', 'terminal'
    )
  ),
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, work_item_id)
);

CREATE TABLE IF NOT EXISTS execution_protocol_attempts (
  agent_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN ('open', 'settled', 'interrupted', 'protocol_violation')
  ),
  source_identity_json TEXT NOT NULL,
  source_generation INTEGER NOT NULL CHECK (source_generation > 0),
  recovery_of_attempt_id TEXT,
  terminal_outcome_id TEXT,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, attempt_id),
  UNIQUE (agent_id, terminal_outcome_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS execution_protocol_one_open_attempt
  ON execution_protocol_attempts(agent_id)
  WHERE lifecycle_state = 'open';

CREATE TABLE IF NOT EXISTS execution_protocol_outcomes (
  agent_id TEXT NOT NULL,
  outcome_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, outcome_id),
  UNIQUE (agent_id, attempt_id),
  FOREIGN KEY (agent_id, attempt_id)
    REFERENCES execution_protocol_attempts(agent_id, attempt_id)
);

CREATE TABLE IF NOT EXISTS execution_protocol_command_results (
  agent_id TEXT NOT NULL,
  command_kind TEXT NOT NULL,
  command_identity TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  references_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, command_kind, command_identity)
);
"#,
    },
    Migration {
        version: 42,
        name: "scheduler_internal_followup_admission",
        sql: "",
    },
    Migration {
        version: 43,
        name: "wait_trigger_identity",
        sql: r#"
ALTER TABLE wait_conditions ADD COLUMN trigger_message_id TEXT;
ALTER TABLE wait_conditions ADD COLUMN triggered_at TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS wait_conditions_trigger_message
  ON wait_conditions(agent_id, trigger_message_id)
  WHERE trigger_message_id IS NOT NULL;
"#,
    },
    Migration {
        version: 44,
        name: "wait_unresolved_owner_uniqueness",
        sql: r#"
CREATE UNIQUE INDEX IF NOT EXISTS wait_conditions_unresolved_agent_owner
  ON wait_conditions(agent_id)
  WHERE work_item_id IS NULL AND status IN ('active', 'triggered');

CREATE UNIQUE INDEX IF NOT EXISTS wait_conditions_unresolved_work_item_owner
  ON wait_conditions(agent_id, work_item_id)
  WHERE work_item_id IS NOT NULL AND status IN ('active', 'triggered');
"#,
    },
    Migration {
        version: 45,
        name: "wait_protocol_cutover",
        sql: "",
    },
    Migration {
        version: 46,
        name: "queue_head_no_progress",
        sql: r#"
CREATE TABLE IF NOT EXISTS queue_head_no_progress (
  message_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  attempts INTEGER NOT NULL CHECK (attempts > 0),
  max_attempts INTEGER NOT NULL CHECK (max_attempts > 0),
  status TEXT NOT NULL CHECK (status IN ('bounded_defer', 'quarantined')),
  first_reason TEXT NOT NULL,
  last_reason TEXT NOT NULL,
  first_deferred_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_queue_head_no_progress_agent_status
  ON queue_head_no_progress(agent_id, status, updated_at);
"#,
    },
    Migration {
        version: 47,
        name: "drop_retired_scheduler_schema",
        sql: "",
    },
    Migration {
        version: 48,
        name: "observer_sync_identity_foundations",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_identity_reservations (
  agent_id TEXT PRIMARY KEY,
  reservation_state TEXT NOT NULL CHECK (reservation_state IN ('active', 'retired')),
  reserved_at TEXT NOT NULL,
  retired_at TEXT,
  source TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS observer_sync_capability_verifications (
  capability TEXT PRIMARY KEY,
  verified INTEGER NOT NULL,
  verified_at TEXT NOT NULL,
  detail TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 49,
        name: "brief_created_event_linkage",
        // The `briefs` column and index live in
        // `ensure_brief_created_event_linkage_schema` so name-accepted
        // upgrade paths without historical evidence tables still apply.
        sql: r#"
CREATE TABLE IF NOT EXISTS brief_created_linkage_uncertain (
  evidence_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  candidate_count INTEGER NOT NULL,
  reason TEXT NOT NULL,
  discovered_at TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 50,
        name: "observer_sync_event_verification_proof",
        // Columns and triggers live in
        // `ensure_observer_sync_event_verification_proof_schema` so
        // name-accepted and downgrade/re-upgrade paths remain idempotent.
        sql: "",
    },
    Migration {
        version: 51,
        name: "audit_event_retention_watermarks",
        sql: r#"
CREATE TABLE IF NOT EXISTS audit_event_retention_watermarks (
  scope_key TEXT PRIMARY KEY,
  oldest_retained_seq INTEGER NOT NULL CHECK (oldest_retained_seq > 0)
);
"#,
    },
    Migration {
        version: 52,
        name: "turn_owner_identity",
        // Columns and index live in `ensure_turn_owner_identity_schema` so
        // baseline and downgrade/re-upgrade paths remain idempotent.
        sql: "",
    },
    Migration {
        version: 53,
        name: "authentication_foundations",
        sql: r#"
CREATE TABLE IF NOT EXISTS auth_users (
  user_id TEXT PRIMARY KEY,
  issuer TEXT NOT NULL,
  subject TEXT NOT NULL,
  display_name TEXT,
  email TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  disabled_at TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_auth_users_issuer_subject
  ON auth_users (issuer, subject);

CREATE TABLE IF NOT EXISTS auth_sessions (
  session_digest TEXT PRIMARY KEY,
  user_id TEXT NOT NULL REFERENCES auth_users(user_id),
  auth_method TEXT NOT NULL,
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_auth_sessions_user
  ON auth_sessions (user_id);

CREATE INDEX IF NOT EXISTS idx_auth_sessions_expiry
  ON auth_sessions (expires_at);

CREATE TABLE IF NOT EXISTS auth_bootstrap_credentials (
  credential_digest TEXT PRIMARY KEY,
  user_id TEXT REFERENCES auth_users(user_id),
  scope TEXT NOT NULL,
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  consumed_at TEXT,
  revoked_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_auth_bootstrap_expiry
  ON auth_bootstrap_credentials (expires_at);

CREATE TABLE IF NOT EXISTS auth_login_transactions (
  transaction_digest TEXT PRIMARY KEY,
  state_digest TEXT NOT NULL UNIQUE,
  nonce_digest TEXT NOT NULL,
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  consumed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_auth_login_expiry
  ON auth_login_transactions (expires_at);
"#,
    },
    Migration {
        version: 54,
        name: "authentication_login_verifier",
        // The column helper is idempotent for downgrade/re-upgrade paths that
        // retain additive authentication schema while losing its migration
        // record.
        sql: "",
    },
    Migration {
        version: 55,
        name: "authentication_unlimited_sessions",
        sql: r#"
ALTER TABLE auth_sessions RENAME TO auth_sessions_previous;

CREATE TABLE auth_sessions (
  session_digest TEXT PRIMARY KEY,
  user_id TEXT NOT NULL REFERENCES auth_users(user_id),
  auth_method TEXT NOT NULL,
  created_at TEXT NOT NULL,
  expires_at TEXT,
  last_seen_at TEXT NOT NULL,
  revoked_at TEXT
);

INSERT INTO auth_sessions (
  session_digest, user_id, auth_method, created_at, expires_at,
  last_seen_at, revoked_at
)
SELECT
  session_digest, user_id, auth_method, created_at, expires_at,
  last_seen_at, revoked_at
FROM auth_sessions_previous;

DROP TABLE auth_sessions_previous;

CREATE INDEX IF NOT EXISTS idx_auth_sessions_user
  ON auth_sessions (user_id);

CREATE INDEX IF NOT EXISTS idx_auth_sessions_expiry
  ON auth_sessions (expires_at);
"#,
    },
    Migration {
        version: 56,
        name: "execution_root_registry_backfill",
        sql: "",
    },
    Migration {
        version: 57,
        name: "agent_display_names",
        sql: "",
    },
    Migration {
        version: 58,
        name: "agent_bootstrap_reconcile",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_bootstraps (
  agent_id TEXT PRIMARY KEY,
  status TEXT NOT NULL CHECK (status IN ('ready', 'degraded')),
  revision INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  FOREIGN KEY (agent_id) REFERENCES agent_identities(agent_id)
);

CREATE INDEX IF NOT EXISTS idx_agent_bootstraps_status
  ON agent_bootstraps(status, updated_at);
"#,
    },
    Migration {
        version: 59,
        name: "agent_canonical_relations",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_lineages (
  child_agent_id TEXT PRIMARY KEY REFERENCES agent_identities(agent_id),
  parent_agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  creation_cause TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 0),
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_lineages_parent
  ON agent_lineages(parent_agent_id, child_agent_id);

CREATE TABLE IF NOT EXISTS agent_supervisions (
  supervision_id TEXT PRIMARY KEY,
  supervisor_agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  child_agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  delegated_from_work_item_id TEXT,
  delegated_from_task_id TEXT,
  state TEXT NOT NULL CHECK (state IN ('active', 'cleanup_required', 'closed')),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_agent_supervisions_active_child
  ON agent_supervisions(child_agent_id)
  WHERE state IN ('active', 'cleanup_required');

CREATE INDEX IF NOT EXISTS idx_agent_supervisions_supervisor
  ON agent_supervisions(supervisor_agent_id, state, child_agent_id);

CREATE TABLE IF NOT EXISTS agent_durability_records (
  agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  durability TEXT NOT NULL CHECK (durability IN ('persistent', 'ephemeral')),
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, revision)
);

CREATE TABLE IF NOT EXISTS agent_lifecycle_attachment_records (
  agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  attachment TEXT NOT NULL CHECK (
    attachment IN ('independent', 'supervision_attached')
  ),
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, revision)
);

CREATE TABLE IF NOT EXISTS agent_capability_policy_records (
  agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, revision)
);

CREATE TABLE IF NOT EXISTS agent_capability_policy_rules (
  agent_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 0),
  rule_index INTEGER NOT NULL CHECK (rule_index >= 0),
  capability_family TEXT NOT NULL,
  effect TEXT NOT NULL CHECK (effect IN ('allow', 'deny')),
  PRIMARY KEY (agent_id, revision, rule_index),
  FOREIGN KEY (agent_id, revision)
    REFERENCES agent_capability_policy_records(agent_id, revision)
    ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS agent_message_policy_records (
  agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  revision INTEGER NOT NULL CHECK (revision >= 0),
  default_effect TEXT NOT NULL CHECK (default_effect IN ('allow', 'deny')),
  created_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, revision)
);

CREATE TABLE IF NOT EXISTS agent_message_policy_rules (
  agent_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 0),
  rule_index INTEGER NOT NULL CHECK (rule_index >= 0),
  principal_kind TEXT NOT NULL,
  principal_id TEXT,
  route TEXT,
  effect TEXT NOT NULL CHECK (effect IN ('allow', 'deny')),
  PRIMARY KEY (agent_id, revision, rule_index),
  FOREIGN KEY (agent_id, revision)
    REFERENCES agent_message_policy_records(agent_id, revision)
    ON DELETE CASCADE
);
"#,
    },
    Migration {
        version: 60,
        name: "agent_message_delivery_ledger",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_message_deliveries (
  delivery_id TEXT PRIMARY KEY,
  target_agent_id TEXT NOT NULL,
  message_id TEXT UNIQUE,
  idempotency_scope TEXT NOT NULL,
  idempotency_key_digest TEXT NOT NULL,
  request_digest TEXT NOT NULL,
  outcome TEXT NOT NULL CHECK (outcome IN ('accepted', 'rejected')),
  state TEXT NOT NULL CHECK (
    state IN (
      'queued', 'dispatched', 'consumed', 'failed',
      'cancelled_by_deletion', 'rejected'
    )
  ),
  state_version INTEGER NOT NULL CHECK (state_version >= 0),
  rejection_code TEXT,
  retryable INTEGER NOT NULL CHECK (retryable IN (0, 1)),
  accepted_at TEXT,
  terminal_at TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  UNIQUE (idempotency_scope, idempotency_key_digest)
);

CREATE INDEX IF NOT EXISTS idx_agent_message_deliveries_target_state
  ON agent_message_deliveries(target_agent_id, state, updated_at);

CREATE INDEX IF NOT EXISTS idx_agent_message_deliveries_message
  ON agent_message_deliveries(message_id)
  WHERE message_id IS NOT NULL;
"#,
    },
    Migration {
        version: 61,
        name: "agent_relation_backfill_audit",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_relation_backfill_runs (
  run_id TEXT PRIMARY KEY,
  status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed')),
  started_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  completed_at TEXT,
  report_json TEXT
);

CREATE TABLE IF NOT EXISTS agent_relation_backfill_outcomes (
  run_id TEXT NOT NULL REFERENCES agent_relation_backfill_runs(run_id),
  agent_id TEXT NOT NULL REFERENCES agent_identities(agent_id),
  identity_revision INTEGER NOT NULL CHECK (identity_revision >= 0),
  outcome TEXT NOT NULL CHECK (outcome IN ('applied', 'unchanged', 'diagnostic')),
  migrated_axes_json TEXT NOT NULL,
  issues_json TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (run_id, agent_id)
);

CREATE INDEX IF NOT EXISTS idx_agent_relation_backfill_outcomes_agent
  ON agent_relation_backfill_outcomes(agent_id, updated_at);
"#,
    },
    Migration {
        version: 62,
        name: "durable_timer_wakes",
        sql: r#"
CREATE TABLE IF NOT EXISTS timer_wakes (
  timer_id TEXT NOT NULL REFERENCES timers(timer_id),
  message_id TEXT NOT NULL UNIQUE,
  fire_count INTEGER NOT NULL CHECK (fire_count > 0),
  status TEXT NOT NULL CHECK (status IN ('pending', 'incorporated', 'cancelled')),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  incorporated_at TEXT,
  cancelled_at TEXT,
  PRIMARY KEY (timer_id, message_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_timer_wakes_one_pending_per_timer
  ON timer_wakes(timer_id) WHERE status = 'pending';
"#,
    },
    Migration {
        version: 63,
        name: "runtime_index_outbox_watermarks",
        sql: r#"
CREATE TABLE IF NOT EXISTS runtime_index_outbox_watermarks (
  agent_id TEXT PRIMARY KEY,
  produced_change_seq INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 64,
        name: "conversation_read_model_phase1",
        // The tables, backfill, and indexes live in
        // `ensure_conversation_read_model_phase1_schema` so name-accepted
        // upgrade paths cannot advertise a partially repaired schema.
        sql: "",
    },
    Migration {
        version: 65,
        name: "task_result_settlements",
        sql: r#"
CREATE TABLE IF NOT EXISTS task_result_settlements (
  result_identity TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE,
  work_item_id TEXT NOT NULL,
  rejoin_generation INTEGER NOT NULL CHECK (rejoin_generation > 0),
  parent_turn_id TEXT NOT NULL,
  state TEXT NOT NULL CHECK (
    state IN ('persisted_pending', 'caller_admitted', 'settled')
  ),
  activation_id TEXT,
  disposition TEXT CHECK (
    disposition IS NULL OR disposition IN (
      'model_delivered', 'owner_closed', 'owner_missing'
    )
  ),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  admitted_at TEXT,
  settled_at TEXT,
  payload_json TEXT NOT NULL,
  CHECK (
    (
      state = 'persisted_pending'
      AND activation_id IS NULL
      AND disposition IS NULL
      AND admitted_at IS NULL
      AND settled_at IS NULL
    )
    OR (
      state = 'caller_admitted'
      AND activation_id IS NOT NULL
      AND disposition IS NULL
      AND admitted_at IS NOT NULL
      AND settled_at IS NULL
    )
    OR (
      state = 'settled'
      AND disposition IS NOT NULL
      AND settled_at IS NOT NULL
    )
  )
);

CREATE INDEX IF NOT EXISTS idx_task_result_settlements_owner_state
  ON task_result_settlements(agent_id, work_item_id, state, created_at);

CREATE INDEX IF NOT EXISTS idx_task_result_settlements_activation
  ON task_result_settlements(agent_id, activation_id, state, created_at)
  WHERE activation_id IS NOT NULL;
"#,
    },
    Migration {
        version: CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION,
        name: CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME,
        sql: "",
    },
    Migration {
        version: OBSERVER_SYNC_LEGACY_RECONCILE_VERSION,
        name: OBSERVER_SYNC_LEGACY_RECONCILE_NAME,
        sql: "",
    },
    Migration {
        version: TURN_REPLAY_SOURCE_INDEX_VERSION,
        name: TURN_REPLAY_SOURCE_INDEX_NAME,
        sql: "",
    },
    Migration {
        version: TASK_RESULT_SETTLEMENT_OWNER_VERSION,
        name: TASK_RESULT_SETTLEMENT_OWNER_NAME,
        sql: r#"
ALTER TABLE task_result_settlements RENAME TO task_result_settlements_v68;

CREATE TABLE task_result_settlements (
  result_identity TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE,
  work_item_id TEXT,
  rejoin_generation INTEGER NOT NULL CHECK (rejoin_generation > 0),
  parent_turn_id TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('persisted_pending', 'caller_admitted', 'settled')),
  activation_id TEXT,
  disposition TEXT CHECK (
    disposition IS NULL OR disposition IN (
      'model_delivered', 'owner_closed', 'owner_missing', 'invalid_or_stale'
    )
  ),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  admitted_at TEXT,
  settled_at TEXT,
  deferred_reason TEXT,
  deferred_at TEXT,
  next_recheck_at TEXT,
  payload_json TEXT NOT NULL,
  CHECK (
    (state = 'persisted_pending' AND activation_id IS NULL AND admitted_at IS NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'caller_admitted' AND activation_id IS NOT NULL AND admitted_at IS NOT NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'settled' AND disposition IS NOT NULL AND settled_at IS NOT NULL)
  )
);

INSERT INTO task_result_settlements (
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  deferred_reason, deferred_at, next_recheck_at, payload_json
)
SELECT
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  NULL, NULL, CASE WHEN state = 'settled' THEN NULL ELSE updated_at END, payload_json
FROM task_result_settlements_v68;

DROP TABLE task_result_settlements_v68;

CREATE INDEX idx_task_result_settlements_owner_state
  ON task_result_settlements(agent_id, work_item_id, state, created_at);
CREATE INDEX idx_task_result_settlements_activation
  ON task_result_settlements(agent_id, activation_id, state, created_at);
CREATE INDEX idx_task_result_settlements_due
  ON task_result_settlements(agent_id, next_recheck_at, state);
"#,
    },
    Migration {
        version: AGENT_DELETION_RETRY_DEADLINE_VERSION,
        name: AGENT_DELETION_RETRY_DEADLINE_NAME,
        sql: r#"
ALTER TABLE agent_deletion_jobs ADD COLUMN next_attempt_at TEXT;

UPDATE agent_deletion_jobs
SET next_attempt_at = updated_at,
    payload_json = json_set(payload_json, '$.next_attempt_at', updated_at)
WHERE status = 'retryable_failed';

DROP INDEX IF EXISTS idx_agent_deletion_jobs_status_updated;

CREATE INDEX idx_agent_deletion_jobs_status_retry_created
  ON agent_deletion_jobs(status, next_attempt_at, created_at);
"#,
    },
    Migration {
        version: MEMORY_REBUILD_KEYSET_INDEXES_VERSION,
        name: MEMORY_REBUILD_KEYSET_INDEXES_NAME,
        sql: "",
    },
    Migration {
        version: WORK_ITEM_AGENT_UPDATED_INDEX_VERSION,
        name: WORK_ITEM_AGENT_UPDATED_INDEX_NAME,
        sql: "",
    },
    Migration {
        version: 73,
        name: "per_agent_brief_read_cursors",
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_brief_read_cursors (
  principal_id TEXT NOT NULL,
  visibility_scope_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  event_log_epoch TEXT NOT NULL,
  read_through_event_seq INTEGER NOT NULL,
  revision INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (principal_id, visibility_scope_id, agent_id, event_log_epoch)
);

CREATE INDEX IF NOT EXISTS idx_agent_brief_read_cursors_agent
  ON agent_brief_read_cursors(agent_id, updated_at);
"#,
    },
    Migration {
        version: 74,
        name: "destructive_operation_fences",
        sql: r#"
CREATE TABLE IF NOT EXISTS destructive_operations (
  operation_id TEXT PRIMARY KEY,
  owner_turn_id TEXT NOT NULL,
  owner_work_item_id TEXT,
  phase TEXT NOT NULL,
  verification_target TEXT NOT NULL,
  recovery_policy TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_destructive_operations_phase
  ON destructive_operations(phase, updated_at);
"#,
    },
    Migration {
        version: 75,
        name: "destructive_operation_command_digest",
        sql: "",
    },
    Migration {
        version: 76,
        name: "authentication_native_redirect",
        sql: "",
    },
    Migration {
        version: 77,
        name: "subagent_reclamation_reminders",
        sql: r#"
CREATE TABLE IF NOT EXISTS subagent_cleanup_observations (
  child_agent_id TEXT PRIMARY KEY,
  parent_agent_id TEXT NOT NULL,
  evidence TEXT NOT NULL,
  observed_since TEXT NOT NULL,
  next_reminder_at TEXT NOT NULL,
  blocker TEXT,
  orphaned INTEGER NOT NULL,
  notice_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_subagent_cleanup_parent_due
  ON subagent_cleanup_observations(parent_agent_id, next_reminder_at, child_agent_id);
CREATE TABLE IF NOT EXISTS subagent_cleanup_outbox (
  parent_agent_id TEXT PRIMARY KEY,
  message_id TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('pending', 'queued', 'settled')),
  message_json TEXT NOT NULL,
  candidates_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_subagent_cleanup_outbox_state ON subagent_cleanup_outbox(state, parent_agent_id);
CREATE TABLE IF NOT EXISTS subagent_cleanup_failure_notices (
  notice_key TEXT PRIMARY KEY,
  brief_id TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 78,
        name: "content_reports",
        sql: r#"
CREATE TABLE IF NOT EXISTS content_reports (
  report_id TEXT PRIMARY KEY,
  reporter_principal TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  category TEXT NOT NULL CHECK (
    category IN (
      'harmful_or_abusive',
      'sexual_content',
      'hate_or_harassment',
      'self_harm',
      'violence',
      'privacy',
      'spam_or_other'
    )
  ),
  description TEXT,
  content_snapshot TEXT NOT NULL,
  content_snapshot_hash TEXT NOT NULL,
  snapshot_truncated INTEGER NOT NULL DEFAULT 0 CHECK (snapshot_truncated IN (0, 1)),
  source_message_created_at TEXT NOT NULL,
  source_origin_json TEXT NOT NULL,
  source_authority_class TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('received', 'reviewed', 'dismissed', 'actioned')),
  client_request_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_content_reports_idempotency
  ON content_reports(
    reporter_principal, agent_id, turn_id, message_id, client_request_id
  )
  WHERE client_request_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_content_reports_created
  ON content_reports(created_at);

CREATE INDEX IF NOT EXISTS idx_content_reports_status_created
  ON content_reports(status, created_at);

CREATE INDEX IF NOT EXISTS idx_content_reports_reporter_created
  ON content_reports(reporter_principal, created_at);
"#,
    },
    Migration {
        version: 79,
        name: "task_reply_consumed_elsewhere_settlement",
        sql: r#"
ALTER TABLE task_result_settlements RENAME TO task_result_settlements_v78;

CREATE TABLE task_result_settlements (
  result_identity TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE,
  work_item_id TEXT,
  rejoin_generation INTEGER NOT NULL CHECK (rejoin_generation > 0),
  parent_turn_id TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('persisted_pending', 'caller_admitted', 'settled')),
  activation_id TEXT,
  disposition TEXT CHECK (
    disposition IS NULL OR disposition IN (
      'model_delivered', 'owner_closed', 'owner_missing', 'invalid_or_stale', 'reply_consumed_elsewhere'
    )
  ),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  admitted_at TEXT,
  settled_at TEXT,
  deferred_reason TEXT,
  deferred_at TEXT,
  next_recheck_at TEXT,
  payload_json TEXT NOT NULL,
  CHECK (
    (state = 'persisted_pending' AND activation_id IS NULL AND admitted_at IS NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'caller_admitted' AND activation_id IS NOT NULL AND admitted_at IS NOT NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'settled' AND disposition IS NOT NULL AND settled_at IS NOT NULL)
  )
);

INSERT INTO task_result_settlements (
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  deferred_reason, deferred_at, next_recheck_at, payload_json
)
SELECT
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  deferred_reason, deferred_at, next_recheck_at, payload_json
FROM task_result_settlements_v78;

DROP TABLE task_result_settlements_v78;

CREATE INDEX idx_task_result_settlements_owner_state
  ON task_result_settlements(agent_id, work_item_id, state, created_at);
CREATE INDEX idx_task_result_settlements_activation
  ON task_result_settlements(agent_id, activation_id, state, created_at);
CREATE INDEX idx_task_result_settlements_due
  ON task_result_settlements(agent_id, next_recheck_at, state);
"#,
    },
    Migration {
        version: 80,
        name: "provider_quota_incidents",
        sql: r#"
CREATE TABLE IF NOT EXISTS provider_quota_incidents (
  identity_key TEXT PRIMARY KEY,
  incident_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  consecutive_failures INTEGER NOT NULL CHECK (consecutive_failures >= 0),
  next_retry_at TEXT,
  last_failure_kind TEXT,
  last_model_ref TEXT,
  opened_at TEXT NOT NULL,
  last_failed_at TEXT NOT NULL,
  resolved_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_provider_quota_incidents_retry
  ON provider_quota_incidents(next_retry_at, consecutive_failures);
"#,
    },
    Migration {
        version: 81,
        name: "messages_trusted_operator_anchor_index",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_messages_agent_trusted_operator
  ON messages(agent_id, message_seq DESC, created_at DESC, message_id DESC)
  WHERE message_seq IS NOT NULL
    AND (
      json_extract(payload_json, '$.authority_class') IN ('operator_instruction', 'trusted_operator')
      OR (
        json_extract(payload_json, '$.authority_class') IS NULL
        AND json_extract(payload_json, '$.trust') IN ('operator_instruction', 'trusted_operator')
      )
    )
    AND json_extract(payload_json, '$.origin.kind') = 'operator';
"#,
    },
    Migration {
        version: 82,
        name: "agent_template_remote_source_retry_deadline",
        sql: r#"
ALTER TABLE agent_template_remote_source_syncs
  ADD COLUMN next_retry_at TEXT;

ALTER TABLE agent_template_remote_source_syncs
  ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_agent_template_remote_source_syncs_retry
  ON agent_template_remote_source_syncs(next_retry_at, retry_count);
"#,
    },
    Migration {
        version: 83,
        name: "task_result_recovery_budget",
        sql: r#"
ALTER TABLE task_result_settlements ADD COLUMN recovery_epoch INTEGER NOT NULL DEFAULT 0;
ALTER TABLE task_result_settlements ADD COLUMN recovery_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE task_result_settlements ADD COLUMN last_recovery_root_attempt_id TEXT;
ALTER TABLE task_result_settlements ADD COLUMN last_recovery_admitted_at TEXT;
ALTER TABLE task_result_settlements ADD COLUMN recovery_paused_at TEXT;
ALTER TABLE task_result_settlements ADD COLUMN recovery_diagnostic_at TEXT;
CREATE TABLE task_result_recovery_admissions (
  result_identity TEXT NOT NULL REFERENCES task_result_settlements(result_identity) ON DELETE CASCADE,
  recovery_epoch INTEGER NOT NULL,
  root_attempt_id TEXT NOT NULL,
  admitted_at TEXT NOT NULL,
  PRIMARY KEY (result_identity, recovery_epoch, root_attempt_id)
);
CREATE INDEX idx_task_result_recovery_paused
  ON task_result_settlements(agent_id, recovery_paused_at)
  WHERE recovery_paused_at IS NOT NULL AND state != 'settled';
"#,
    },
    Migration {
        version: 84,
        name: "interrupted_replay_source_final_settlement",
        sql: r#"
ALTER TABLE task_result_settlements RENAME TO task_result_settlements_v83;

CREATE TABLE task_result_settlements (
  result_identity TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE,
  work_item_id TEXT,
  rejoin_generation INTEGER NOT NULL CHECK (rejoin_generation > 0),
  parent_turn_id TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('persisted_pending', 'caller_admitted', 'settled')),
  activation_id TEXT,
  disposition TEXT CHECK (
    disposition IS NULL OR disposition IN (
      'model_delivered', 'owner_closed', 'owner_missing', 'invalid_or_stale',
      'reply_consumed_elsewhere', 'interrupted_replay_source_final'
    )
  ),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  admitted_at TEXT,
  settled_at TEXT,
  deferred_reason TEXT,
  deferred_at TEXT,
  next_recheck_at TEXT,
  payload_json TEXT NOT NULL,
  recovery_epoch INTEGER NOT NULL DEFAULT 0,
  recovery_attempts INTEGER NOT NULL DEFAULT 0,
  last_recovery_root_attempt_id TEXT,
  last_recovery_admitted_at TEXT,
  recovery_paused_at TEXT,
  recovery_diagnostic_at TEXT,
  CHECK (
    (state = 'persisted_pending' AND activation_id IS NULL AND admitted_at IS NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'caller_admitted' AND activation_id IS NOT NULL AND admitted_at IS NOT NULL
      AND disposition IS NULL AND settled_at IS NULL)
    OR (state = 'settled' AND disposition IS NOT NULL AND settled_at IS NOT NULL)
  )
);

INSERT INTO task_result_settlements (
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  deferred_reason, deferred_at, next_recheck_at, payload_json,
  recovery_epoch, recovery_attempts, last_recovery_root_attempt_id,
  last_recovery_admitted_at, recovery_paused_at, recovery_diagnostic_at
)
SELECT
  result_identity, agent_id, task_id, message_id, work_item_id,
  rejoin_generation, parent_turn_id, state, activation_id, disposition,
  created_at, updated_at, admitted_at, settled_at,
  deferred_reason, deferred_at, next_recheck_at, payload_json,
  recovery_epoch, recovery_attempts, last_recovery_root_attempt_id,
  last_recovery_admitted_at, recovery_paused_at, recovery_diagnostic_at
FROM task_result_settlements_v83;

DROP TABLE task_result_settlements_v83;

-- SQLite rewrites the admissions FK to the renamed table, so rebuild it
-- against the new settlement table while preserving charged roots.
ALTER TABLE task_result_recovery_admissions RENAME TO task_result_recovery_admissions_v83;

CREATE TABLE task_result_recovery_admissions (
  result_identity TEXT NOT NULL REFERENCES task_result_settlements(result_identity) ON DELETE CASCADE,
  recovery_epoch INTEGER NOT NULL,
  root_attempt_id TEXT NOT NULL,
  admitted_at TEXT NOT NULL,
  PRIMARY KEY (result_identity, recovery_epoch, root_attempt_id)
);

INSERT INTO task_result_recovery_admissions (
  result_identity, recovery_epoch, root_attempt_id, admitted_at
)
SELECT
  result_identity, recovery_epoch, root_attempt_id, admitted_at
FROM task_result_recovery_admissions_v83;

DROP TABLE task_result_recovery_admissions_v83;

CREATE INDEX idx_task_result_settlements_owner_state
  ON task_result_settlements(agent_id, work_item_id, state, created_at);
CREATE INDEX idx_task_result_settlements_activation
  ON task_result_settlements(agent_id, activation_id, state, created_at);
CREATE INDEX idx_task_result_settlements_due
  ON task_result_settlements(agent_id, next_recheck_at, state);
CREATE INDEX idx_task_result_recovery_paused
  ON task_result_settlements(agent_id, recovery_paused_at)
  WHERE recovery_paused_at IS NOT NULL AND state != 'settled';
"#,
    },
    Migration {
        version: 85,
        name: "briefs_agent_latest_index",
        // Name-accepted legacy upgrades can lack historical evidence tables.
        sql: "",
    },
    Migration {
        version: 86,
        name: "provider_admission_fences",
        sql: r#"
ALTER TABLE provider_quota_incidents ADD COLUMN server_not_before TEXT;
ALTER TABLE provider_quota_incidents ADD COLUMN probe_token TEXT;
ALTER TABLE provider_quota_incidents ADD COLUMN probe_lease_until TEXT;
ALTER TABLE provider_quota_incidents ADD COLUMN cooldown_policy TEXT;

CREATE TABLE provider_transport_incidents (
  identity_key TEXT PRIMARY KEY,
  incident_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  consecutive_failures INTEGER NOT NULL CHECK (consecutive_failures >= 0),
  next_retry_at TEXT,
  last_failure_kind TEXT,
  last_model_ref TEXT,
  opened_at TEXT NOT NULL,
  last_failed_at TEXT NOT NULL,
  resolved_at TEXT,
  server_not_before TEXT,
  probe_token TEXT,
  probe_lease_until TEXT,
  cooldown_policy TEXT
);
CREATE INDEX idx_provider_transport_incidents_retry
  ON provider_transport_incidents(next_retry_at, consecutive_failures);

CREATE TABLE provider_recovery_episodes (
  episode_key TEXT PRIMARY KEY,
  binding_json TEXT NOT NULL,
  budget_kind TEXT NOT NULL CHECK (budget_kind IN ('network', 'operator')),
  revision INTEGER NOT NULL CHECK (revision > 0),
  epoch INTEGER NOT NULL CHECK (epoch > 0),
  state TEXT NOT NULL CHECK (state IN ('ready', 'cooling', 'budget_exhausted', 'resolved')),
  request_count INTEGER NOT NULL CHECK (request_count BETWEEN 0 AND 3),
  total_requests INTEGER NOT NULL CHECK (total_requests >= request_count),
  candidate_cursor INTEGER NOT NULL CHECK (candidate_cursor >= 0),
  failed_epochs INTEGER NOT NULL CHECK (failed_epochs >= 0),
  not_before TEXT,
  side_effect_boundary INTEGER NOT NULL CHECK (side_effect_boundary IN (0, 1)),
  opened_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE provider_recovery_requests (
  request_id TEXT PRIMARY KEY,
  episode_key TEXT NOT NULL REFERENCES provider_recovery_episodes(episode_key),
  epoch INTEGER NOT NULL CHECK (epoch > 0),
  revision INTEGER NOT NULL CHECK (revision > 0),
  scopes_json TEXT NOT NULL,
  outcome TEXT CHECK (outcome IN ('available_response', 'non_recovery_response', 'network_failure', 'other_failure')),
  failed_scope_json TEXT,
  dispatched_at TEXT NOT NULL,
  settled_at TEXT
);
CREATE INDEX idx_provider_recovery_requests_episode
  ON provider_recovery_requests(episode_key, epoch);

CREATE TABLE provider_queue_parking (
  agent_id TEXT NOT NULL CHECK (length(agent_id) > 0),
  message_id TEXT NOT NULL CHECK (length(message_id) > 0),
  chain_fingerprint TEXT NOT NULL CHECK (length(chain_fingerprint) > 0),
  episode_key TEXT NOT NULL CHECK (length(episode_key) > 0),
  not_before TEXT NOT NULL,
  reason TEXT NOT NULL CHECK (reason IN ('chain_cooling', 'recovery_budget_exhausted')),
  PRIMARY KEY (agent_id, message_id)
);
CREATE INDEX idx_provider_queue_parking_recheck
  ON provider_queue_parking(agent_id, not_before);
"#,
    },
    Migration {
        version: 87,
        name: "agent_message_wait_reply_outcomes",
        sql: r#"
CREATE TABLE agent_message_wait_outcomes (
  task_id TEXT PRIMARY KEY,
  owner_agent_id TEXT NOT NULL,
  payload_json TEXT NOT NULL
);
CREATE INDEX idx_agent_message_wait_outcomes_owner
  ON agent_message_wait_outcomes(owner_agent_id);
"#,
    },
    Migration {
        version: 88,
        name: "provider_route_throttle_and_rate_limit_outcomes",
        sql: r#"
CREATE TABLE provider_route_throttle_incidents (
  identity_key TEXT PRIMARY KEY,
  incident_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  consecutive_failures INTEGER NOT NULL CHECK (consecutive_failures >= 0),
  next_retry_at TEXT,
  last_failure_kind TEXT,
  last_model_ref TEXT,
  opened_at TEXT NOT NULL,
  last_failed_at TEXT NOT NULL,
  resolved_at TEXT,
  server_not_before TEXT,
  probe_token TEXT,
  probe_lease_until TEXT,
  cooldown_policy TEXT
);
CREATE INDEX idx_provider_route_throttle_incidents_retry
  ON provider_route_throttle_incidents(next_retry_at, consecutive_failures);

CREATE TABLE provider_recovery_requests_v88 (
  request_id TEXT PRIMARY KEY,
  episode_key TEXT NOT NULL REFERENCES provider_recovery_episodes(episode_key),
  epoch INTEGER NOT NULL CHECK (epoch > 0),
  revision INTEGER NOT NULL CHECK (revision > 0),
  scopes_json TEXT NOT NULL,
  outcome TEXT CHECK (outcome IN ('available_response', 'non_recovery_response', 'network_failure', 'rate_limited', 'other_failure')),
  failed_scope_json TEXT,
  dispatched_at TEXT NOT NULL,
  settled_at TEXT
);
INSERT INTO provider_recovery_requests_v88 (
  request_id, episode_key, epoch, revision, scopes_json, outcome,
  failed_scope_json, dispatched_at, settled_at
)
SELECT request_id, episode_key, epoch, revision, scopes_json, outcome,
       failed_scope_json, dispatched_at, settled_at
FROM provider_recovery_requests ORDER BY rowid;
DROP TABLE provider_recovery_requests;
ALTER TABLE provider_recovery_requests_v88 RENAME TO provider_recovery_requests;
CREATE INDEX idx_provider_recovery_requests_episode
  ON provider_recovery_requests(episode_key, epoch);
"#,
    },
    Migration {
        version: 89,
        name: "provider_candidate_payment_required",
        sql: r#"
CREATE TABLE provider_candidate_incidents (
  identity_key TEXT PRIMARY KEY,
  incident_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  consecutive_failures INTEGER NOT NULL CHECK (consecutive_failures >= 0),
  next_retry_at TEXT,
  last_failure_kind TEXT,
  last_model_ref TEXT,
  opened_at TEXT NOT NULL,
  last_failed_at TEXT NOT NULL,
  resolved_at TEXT,
  server_not_before TEXT,
  probe_token TEXT,
  probe_lease_until TEXT,
  cooldown_policy TEXT
);
CREATE INDEX idx_provider_candidate_incidents_retry
  ON provider_candidate_incidents(next_retry_at, consecutive_failures);

CREATE TABLE provider_recovery_requests_v89 (
  request_id TEXT PRIMARY KEY,
  episode_key TEXT NOT NULL REFERENCES provider_recovery_episodes(episode_key),
  epoch INTEGER NOT NULL CHECK (epoch > 0),
  revision INTEGER NOT NULL CHECK (revision > 0),
  scopes_json TEXT NOT NULL,
  outcome TEXT CHECK (outcome IN ('available_response', 'non_recovery_response', 'network_failure', 'rate_limited', 'payment_required', 'other_failure')),
  failed_scope_json TEXT,
  dispatched_at TEXT NOT NULL,
  settled_at TEXT
);
INSERT INTO provider_recovery_requests_v89 (
  request_id, episode_key, epoch, revision, scopes_json, outcome,
  failed_scope_json, dispatched_at, settled_at
)
SELECT request_id, episode_key, epoch, revision, scopes_json, outcome,
       failed_scope_json, dispatched_at, settled_at
FROM provider_recovery_requests ORDER BY rowid;
DROP TABLE provider_recovery_requests;
ALTER TABLE provider_recovery_requests_v89 RENAME TO provider_recovery_requests;
CREATE INDEX idx_provider_recovery_requests_episode
  ON provider_recovery_requests(episode_key, epoch);
"#,
    },
    Migration {
        version: 90,
        name: "provider_cooldown_safe_cause",
        sql: r#"
ALTER TABLE provider_quota_incidents ADD COLUMN cause_json TEXT;
ALTER TABLE provider_transport_incidents ADD COLUMN cause_json TEXT;
ALTER TABLE provider_route_throttle_incidents ADD COLUMN cause_json TEXT;
ALTER TABLE provider_candidate_incidents ADD COLUMN cause_json TEXT;
"#,
    },
    Migration {
        version: 91,
        name: "provider_recovery_deterministic_outcomes",
        sql: r#"
CREATE TABLE provider_recovery_requests_v91 (
  request_id TEXT PRIMARY KEY,
  episode_key TEXT NOT NULL REFERENCES provider_recovery_episodes(episode_key),
  epoch INTEGER NOT NULL CHECK (epoch > 0),
  revision INTEGER NOT NULL CHECK (revision > 0),
  scopes_json TEXT NOT NULL,
  outcome TEXT CHECK (outcome IN ('available_response', 'non_recovery_response', 'network_failure', 'rate_limited', 'payment_required', 'auth_failure', 'contract_failure', 'other_failure')),
  failed_scope_json TEXT,
  dispatched_at TEXT NOT NULL,
  settled_at TEXT
);
INSERT INTO provider_recovery_requests_v91 (
  request_id, episode_key, epoch, revision, scopes_json, outcome,
  failed_scope_json, dispatched_at, settled_at
)
SELECT request_id, episode_key, epoch, revision, scopes_json, outcome,
       failed_scope_json, dispatched_at, settled_at
FROM provider_recovery_requests ORDER BY rowid;
DROP TABLE provider_recovery_requests;
ALTER TABLE provider_recovery_requests_v91 RENAME TO provider_recovery_requests;
CREATE INDEX idx_provider_recovery_requests_episode
  ON provider_recovery_requests(episode_key, epoch);
"#,
    },
    Migration {
        version: 92,
        name: "source_revision_repair_blocks",
        sql: r#"
CREATE TABLE source_revision_repair_blocks (
  episode_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  incarnation INTEGER NOT NULL,
  signature TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  source_revision INTEGER NOT NULL,
  durable_revision INTEGER NOT NULL,
  first_message_id TEXT NOT NULL,
  first_attempt_id TEXT,
  first_source_json TEXT,
  rejection TEXT NOT NULL,
  opened_at TEXT NOT NULL,
  last_observed_at TEXT NOT NULL,
  resolved_at TEXT
);
CREATE UNIQUE INDEX idx_source_revision_repair_block_active
  ON source_revision_repair_blocks(agent_id, incarnation, signature)
  WHERE resolved_at IS NULL;
CREATE TABLE source_revision_repair_block_sources (
  agent_id TEXT NOT NULL,
  incarnation INTEGER NOT NULL,
  message_id TEXT NOT NULL,
  episode_id TEXT NOT NULL REFERENCES source_revision_repair_blocks(episode_id) ON DELETE CASCADE,
  PRIMARY KEY (agent_id, incarnation, message_id, episode_id)
);
CREATE TABLE source_revision_repair_block_publications (
  publication_id TEXT PRIMARY KEY,
  episode_id TEXT NOT NULL REFERENCES source_revision_repair_blocks(episode_id) ON DELETE CASCADE,
  brief_json TEXT NOT NULL,
  created_event_seq INTEGER
);
"#,
    },
    Migration {
        version: 93,
        name: "episode_memory_results",
        sql: r#"
CREATE TABLE IF NOT EXISTS episode_memory_results (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL CHECK (identity_incarnation > 0),
  turn_id TEXT NOT NULL,
  phase_version TEXT NOT NULL,
  command_digest TEXT NOT NULL,
  invocation_json TEXT NOT NULL,
  finalized_episode_id TEXT,
  result_json TEXT NOT NULL,
  committed_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, identity_incarnation, turn_id, phase_version)
);
CREATE INDEX IF NOT EXISTS idx_episode_memory_results_episode_scope
  ON episode_memory_results(agent_id, identity_incarnation, finalized_episode_id)
  WHERE finalized_episode_id IS NOT NULL;
"#,
    },
    Migration {
        version: 94,
        name: "explicit_episode_continuity",
        sql: schema::EPISODE_CONTINUITY_SCHEMA,
    },
    Migration {
        version: 95,
        name: "control_command_receipts_and_cancellation_obligations",
        sql: schema::CONTROL_TRANSITION_SCHEMA,
    },
    Migration {
        version: 96,
        name: "qualified_input_evidence",
        sql: schema::INPUT_EVIDENCE_SCHEMA,
    },
    Migration {
        version: 97,
        name: "original_input_mutation_receipts",
        sql: schema::INPUT_MUTATION_RECEIPT_SCHEMA,
    },
    Migration {
        version: 98,
        name: "qualified_work_wait_continuation",
        sql: schema::WORK_DOMAIN_SCHEMA,
    },
    Migration {
        version: 99,
        name: "actual_dispatch_memory_responsibility",
        sql: schema::DISPATCH_MEMORY_SCHEMA,
    },
    Migration {
        version: schema::TASK_DOMAIN_VERSION,
        name: "qualified_task_result_domain",
        sql: schema::TASK_DOMAIN_SCHEMA,
    },
    Migration {
        version: 101,
        name: "qualified_scheduling_domain",
        sql: schema::SCHEDULING_SCHEMA,
    },
    Migration {
        version: schema::INPUT_NATIVE_BIRTH_VERSION,
        name: "original_input_birth_frontier",
        sql: schema::INPUT_NATIVE_BIRTH_SCHEMA,
    },
    Migration {
        version: schema::CURRENT_READ_WRITES_VERSION,
        name: "original_current_read_qualification",
        sql: schema::CURRENT_READ_WRITES_SCHEMA,
    },
    Migration {
        version: schema::COMMAND_TASK_CREATION_VERSION,
        name: "original_turnless_command_creation",
        sql: schema::COMMAND_TASK_CREATION_SCHEMA,
    },
    Migration {
        version: 105,
        name: "index_receipt_scope_for_deletion_maintenance",
        sql: schema::RECEIPT_SCOPE_INDEX_SCHEMA,
    },
    Migration {
        version: 106,
        name: "index_recent_transcript_window",
        sql: "",
    },
    Migration {
        version: 107,
        name: "index_turn_transcript_qualification",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_input_evidence_current_transcript_turn
  ON input_evidence_current(
    agent_id, identity_incarnation, json_extract(fingerprint_json,'$.related_turn_id'), record_id
  ) WHERE family='transcript';
CREATE INDEX IF NOT EXISTS idx_input_evidence_eligibility_transcript_turn
  ON input_evidence_eligibility(
    seed_id, json_extract(fingerprint_json,'$.related_turn_id'), record_id
  ) WHERE family='transcript';
CREATE INDEX IF NOT EXISTS idx_input_evidence_recovery_transcript_turn
  ON input_evidence_seed_recovery_current(
    seed_id, json_extract(fingerprint_json,'$.related_turn_id'), record_id
  ) WHERE family='transcript';
"#,
    },
    Migration {
        version: 108,
        name: "index_task_result_settlement_by_task",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_task_result_settlements_agent_task_identity
  ON task_result_settlements(agent_id, task_id, result_identity);
"#,
    },
    Migration {
        version: 109,
        name: "index_startup_recovery_sources",
        sql: "",
    },
    Migration {
        version: 110,
        name: "index_active_recovery_queue",
        sql: r#"
CREATE INDEX IF NOT EXISTS idx_queue_entries_active_recovery
  ON queue_entries(message_id, agent_id, status)
  WHERE status NOT IN ('processed','aborted','dropped','quarantined');
"#,
    },
    Migration {
        version: 111,
        name: "current_run_abort_intents",
        sql: schema::CURRENT_RUN_ABORT_SCHEMA,
    },
    Migration {
        version: 112,
        name: "turn_activation_attachments",
        sql: "",
    },
    Migration {
        version: 113,
        name: "retire_work_item_needs_repair",
        // SQLite cannot drop the retired `needs_repair` member from the
        // lifecycle CHECK constraint in place, so the table is rebuilt.
        // Legacy rows keep their payload; the load path re-evaluates them
        // against the durable WorkItem revision.
        sql: r#"
CREATE TABLE execution_protocol_work_items_retired_needs_repair (
  agent_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  source_revision INTEGER NOT NULL CHECK (source_revision > 0),
  generation INTEGER NOT NULL CHECK (generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN ('runnable', 'in_flight', 'waiting', 'paused', 'terminal')
  ),
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, work_item_id)
);

INSERT INTO execution_protocol_work_items_retired_needs_repair (
  agent_id, work_item_id, source_revision, generation, lifecycle_state, payload_json
)
SELECT
  agent_id,
  work_item_id,
  source_revision,
  generation,
  CASE lifecycle_state WHEN 'needs_repair' THEN 'paused' ELSE lifecycle_state END,
  payload_json
FROM execution_protocol_work_items;

DROP TABLE execution_protocol_work_items;

ALTER TABLE execution_protocol_work_items_retired_needs_repair
  RENAME TO execution_protocol_work_items;
"#,
    },
    Migration {
        version: 114,
        name: "index_canonical_event_page_kind",
        sql: schema::EVENT_PAGE_KIND_INDEX,
    },
    Migration {
        version: 115,
        name: "retire_outcome_needs_repair",
        // `execution_protocol_outcomes.payload_json` has no lifecycle CHECK, so
        // the retired encoding converges in place. The same transaction
        // refreshes the input-evidence fingerprints that froze the old bytes.
        sql: "",
    },
    Migration {
        version: 116,
        name: "repair_retired_outcome_current_fingerprint",
        sql: "",
    },
    Migration {
        version: 117,
        name: "agent_message_chain_budgets",
        // One row per accepted message chain. Every branch of the chain shares
        // the delivery allowance; no historical delivery is backfilled.
        sql: r#"
CREATE TABLE IF NOT EXISTS agent_message_chain_budgets (
  chain_id TEXT NOT NULL PRIMARY KEY,
  max_deliveries INTEGER NOT NULL CHECK (max_deliveries > 0),
  accepted_count INTEGER NOT NULL
    CHECK (accepted_count >= 1 AND accepted_count <= max_deliveries),
  created_at TEXT NOT NULL
);
"#,
    },
    Migration {
        version: 118,
        name: "operator_inbox",
        sql: r#"
CREATE TABLE operator_inbox_work_owners (
  work_item_id TEXT PRIMARY KEY REFERENCES work_items(work_item_id) ON DELETE CASCADE,
  principal_id TEXT NOT NULL
);
CREATE TABLE operator_inbox_recent (
  principal_id TEXT NOT NULL,
  brief_id TEXT NOT NULL REFERENCES briefs(evidence_id) ON DELETE CASCADE,
  agent_id TEXT NOT NULL,
  work_item_id TEXT,
  priority INTEGER NOT NULL CHECK (priority BETWEEN 1 AND 3),
  created_at TEXT NOT NULL,
  PRIMARY KEY (principal_id, brief_id)
);
CREATE INDEX idx_operator_inbox_recent ON operator_inbox_recent(principal_id, created_at DESC, brief_id);
CREATE TABLE operator_inbox_causes (
  principal_id TEXT NOT NULL,
  priority INTEGER NOT NULL,
  cause_id TEXT NOT NULL,
  brief_id TEXT NOT NULL,
  PRIMARY KEY (principal_id, priority, cause_id),
  FOREIGN KEY (principal_id, brief_id)
    REFERENCES operator_inbox_recent(principal_id, brief_id) ON DELETE CASCADE
);
CREATE INDEX idx_operator_inbox_causes_brief ON operator_inbox_causes(principal_id, brief_id);
"#,
    },
    Migration {
        version: 119,
        name: "retire_work_item_in_flight",
        // Preserve the admission generation for a matching open attempt; the
        // normal interruption path will advance it. Exact resumes may already
        // have resolved their wait, unlike other admissions on Waiting work.
        sql: r#"
CREATE TABLE execution_protocol_work_items_agent_owned (
  agent_id TEXT NOT NULL,
  work_item_id TEXT NOT NULL,
  source_revision INTEGER NOT NULL CHECK (source_revision > 0),
  generation INTEGER NOT NULL CHECK (generation >= 0),
  lifecycle_state TEXT NOT NULL CHECK (
    lifecycle_state IN ('runnable', 'waiting', 'paused', 'terminal')
  ),
  payload_json TEXT NOT NULL,
  PRIMARY KEY (agent_id, work_item_id)
);

WITH legacy_owner AS (
  SELECT w.*,
         a.attempt_id AS open_attempt_id,
         CASE json_extract(a.source_identity_json, '$.kind')
           WHEN 'triggered_wait' THEN json_extract(a.source_identity_json, '$.wait_id')
         END AS exact_wait_id
  FROM execution_protocol_work_items w
  LEFT JOIN execution_protocol_attempts a
    ON w.lifecycle_state = 'in_flight'
    AND a.agent_id = w.agent_id
    AND a.attempt_id = json_extract(w.payload_json, '$.state.attempt_id')
    AND a.lifecycle_state = 'open'
    AND json_extract(a.payload_json, '$.binding.kind') = 'work_item'
    AND json_extract(a.payload_json, '$.binding.work_item_id') = w.work_item_id
    AND json_extract(a.payload_json, '$.admitted_fences.work_item_generation') = w.generation
), normalized AS (
  SELECT legacy_owner.*,
         CASE WHEN lifecycle_state = 'in_flight' AND open_attempt_id IS NULL
           THEN CASE WHEN generation < 9223372036854775807 THEN generation + 1 END
           ELSE generation
         END AS next_generation,
         CASE WHEN open_attempt_id IS NOT NULL THEN COALESCE((
           SELECT c.wait_condition_id
             FROM temp.work_item_in_flight_migration_waits c
            WHERE c.wait_condition_id = legacy_owner.exact_wait_id
              AND c.agent_id = legacy_owner.agent_id
              AND c.work_item_id = legacy_owner.work_item_id
              AND c.status IN ('active', 'triggered', 'resolved')
         ), (
           SELECT c.wait_condition_id
             FROM temp.work_item_in_flight_migration_waits c
            WHERE c.agent_id = legacy_owner.agent_id
              AND c.work_item_id = legacy_owner.work_item_id
              AND c.status IN ('active', 'triggered')
            ORDER BY c.created_at DESC, c.wait_condition_id DESC
            LIMIT 1
         )) END AS wait_id
  FROM legacy_owner
)
INSERT INTO execution_protocol_work_items_agent_owned (
  agent_id, work_item_id, source_revision, generation, lifecycle_state, payload_json
)
SELECT agent_id, work_item_id, source_revision, next_generation,
       CASE WHEN lifecycle_state <> 'in_flight' THEN lifecycle_state
            WHEN wait_id IS NOT NULL THEN 'waiting'
            ELSE 'runnable' END,
       CASE WHEN lifecycle_state <> 'in_flight' THEN payload_json
            WHEN wait_id IS NOT NULL THEN json_set(payload_json, '$.state',
              json_object('state', 'waiting', 'generation', next_generation,
                          'wait', json_object('wait_id', wait_id)))
            ELSE json_set(payload_json, '$.state',
              json_object('state', 'runnable', 'generation', next_generation)) END
FROM normalized;
"#,
    },
    Migration {
        version: 120,
        name: "turn_content_deletion",
        // `content_deleted_at` and the pending deletion queue live in
        // `ensure_turn_content_deletion_schema` so compacted baselines that
        // never materialized `turn_records` stay upgrade-safe.
        sql: "",
    },
    Migration {
        version: 121,
        name: "retire_destructive_operation_scheduler",
        // The hook handles data cleanup on compacted baselines with optional tables.
        sql: "DROP TABLE IF EXISTS destructive_operations;",
    },
    Migration {
        version: 122,
        name: "usage_attempts",
        // Attempt-level usage ledger. One row per provider attempt that reached
        // a transport; rounds and turns never add a second row. Missing wire
        // usage is recorded as NULL tokens plus `token_usage_source='missing'`
        // so underestimated cost stays observable instead of reading as zero.
        sql: "CREATE TABLE IF NOT EXISTS usage_attempts (
  attempt_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  work_item_id TEXT,
  task_id TEXT,
  round_index INTEGER,
  attempt_index INTEGER NOT NULL,
  started_at TEXT NOT NULL,
  day TEXT NOT NULL,
  provider TEXT NOT NULL,
  endpoint TEXT NOT NULL,
  model_id TEXT NOT NULL,
  model_ref TEXT NOT NULL,
  transport TEXT,
  service_tier TEXT,
  outcome TEXT NOT NULL,
  failure_category TEXT,
  uncached_input_tokens INTEGER,
  cache_read_tokens INTEGER,
  cache_write_tokens INTEGER,
  output_tokens INTEGER,
  reasoning_tokens INTEGER,
  token_usage_source TEXT NOT NULL,
  trace_id TEXT,
  span_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_usage_attempts_day ON usage_attempts(day);
CREATE INDEX IF NOT EXISTS idx_usage_attempts_agent_day ON usage_attempts(agent_id, day);
CREATE INDEX IF NOT EXISTS idx_usage_attempts_model_day ON usage_attempts(model_ref, day);",
    },
    Migration {
        version: 123,
        name: "repair_retired_destructive_operation_turn_fingerprints",
        // The v121 fence retirement rewrote `turn_records.payload_json`
        // without refreshing frozen Turn input evidence; the hook below
        // re-freezes the drifted fingerprints. Table DDL is unchanged.
        sql: "",
    },
    Migration {
        version: 124,
        name: "repair_turn_terminal_and_work_execution_input_evidence",
        // #4675: Turn terminalization (and the #4699 work-item
        // source-revision repair tool before its in-transaction refreeze)
        // rewrote canonical payloads without refreshing frozen
        // input-evidence fingerprints. The hook below re-freezes drifted
        // rows with family-separated, byte-verified predicates. Table DDL
        // is unchanged.
        sql: "",
    },
    Migration {
        version: 125,
        name: "canonical_work_ownership",
        sql: schema::CANONICAL_WORK_OWNERSHIP_SCHEMA,
    },
    Migration {
        version: 126,
        name: "provider_recovery_successors",
        sql: r#"
CREATE TABLE IF NOT EXISTS provider_recovery_budget_baselines (
  agent_id TEXT NOT NULL,
  root_message_id TEXT NOT NULL,
  legacy_used INTEGER NOT NULL CHECK (legacy_used BETWEEN 0 AND 64),
  stop_reason TEXT,
  PRIMARY KEY (agent_id, root_message_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS provider_recovery_successors (
  agent_id TEXT NOT NULL,
  root_message_id TEXT NOT NULL,
  source_turn_id TEXT NOT NULL,
  successor_message_id TEXT NOT NULL,
  PRIMARY KEY (agent_id, root_message_id, source_turn_id),
  UNIQUE (agent_id, source_turn_id)
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 127,
        name: "acp_model_requests",
        sql: r#"
CREATE TABLE acp_model_requests (
  agent_id TEXT PRIMARY KEY,
  incarnation INTEGER NOT NULL,
  revision INTEGER NOT NULL,
  model_id TEXT
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 128,
        name: "canonical_scheduling_ownership",
        sql: schema::CANONICAL_SCHEDULING_OWNERSHIP_SCHEMA,
    },
    Migration {
        version: 129,
        name: "canonical_current_read_ownership",
        sql: schema::CANONICAL_CURRENT_READ_OWNERSHIP_SCHEMA,
    },
    Migration {
        version: 130,
        name: "canonical_input_evidence_ownership",
        sql: schema::CANONICAL_INPUT_EVIDENCE_OWNERSHIP_SCHEMA,
    },
    Migration {
        version: 131,
        name: "canonical_task_ownership",
        sql: CANONICAL_TASK_OWNERSHIP_SCHEMA,
    },
    Migration {
        version: 132,
        name: "repair_input_evidence_ownership",
        sql: "",
    },
    Migration {
        version: SHADOW_QUALIFICATION_RETIREMENT_VERSION,
        name: RETIRE_SHADOW_QUALIFICATION_TABLES_NAME,
        sql: "",
    },
    Migration {
        version: STORAGE_DOMAINS_RETIREMENT_VERSION,
        name: RETIRE_STORAGE_DOMAINS_NAME,
        sql: "",
    },
    Migration {
        version: 135,
        name: "pending_queue_dispatch_order",
        sql: PENDING_QUEUE_DISPATCH_ORDER,
    },
    Migration {
        version: 136,
        name: "queue_message_dispositions",
        sql: r#"
CREATE TABLE queue_message_dispositions (
    agent_id TEXT NOT NULL,
    identity_incarnation INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK(disposition IN ('degraded','dead_lettered')),
    event_seq INTEGER NOT NULL,
    audit_event_id TEXT NOT NULL,
    disposed_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    activation_id TEXT,
    acknowledged_at TEXT CHECK (acknowledged_at IS NULL OR disposition='dead_lettered'),
    CHECK ((disposition='degraded') = (activation_id IS NOT NULL)),
    PRIMARY KEY (agent_id, identity_incarnation, message_id),
    UNIQUE (agent_id, identity_incarnation, event_seq)
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 137,
        name: "task_worktree_settlements",
        sql: r#"
-- An intent is an admission fence even after its cleanup outcome is recorded.
-- Do not cascade it away with a Task or an agent state snapshot.
CREATE TABLE task_worktree_settlements (
    parent_id TEXT NOT NULL CHECK (length(parent_id) > 0),
    parent_incarnation INTEGER NOT NULL CHECK (parent_incarnation > 0),
    task_id TEXT NOT NULL CHECK (length(task_id) > 0),
    child_id TEXT NOT NULL CHECK (length(child_id) > 0),
    child_incarnation INTEGER NOT NULL CHECK (child_incarnation > 0),
    execution_root_id TEXT NOT NULL CHECK (length(execution_root_id) > 0),
    nonce TEXT NOT NULL UNIQUE,
    outcome_json TEXT CHECK (
        outcome_json IS NULL OR (json_valid(outcome_json) AND json_type(outcome_json) = 'object')
    ),
    PRIMARY KEY (parent_id, parent_incarnation, task_id),
    UNIQUE (child_id, child_incarnation)
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 138,
        name: "drop_agent_identity_name_unique",
        // Display names are labels only: routing and audit bind to the
        // immutable agent_id + incarnation, so the global name uniqueness
        // index is retired (#5180).
        sql: r#"
DROP INDEX IF EXISTS idx_agent_identities_name_unique;
"#,
    },
    Migration {
        version: 139,
        name: "acp_profile_model_choices",
        // Persist last-observed ACP model choices keyed by (profile_name,
        // config_fingerprint) so ACP agents can pre-select models before their
        // first turn, after idle retirement, or after daemon restart (#5366).
        sql: r#"
CREATE TABLE acp_profile_model_choices (
    profile_name TEXT NOT NULL,
    config_fingerprint TEXT NOT NULL,
    choices_json TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    PRIMARY KEY (profile_name, config_fingerprint)
) WITHOUT ROWID;
"#,
    },
    Migration {
        version: 140,
        name: "startup_tombstone_exceptions",
        sql: concat!(
            "CREATE INDEX idx_startup_tombstone_exceptions ON agent_identities(agent_id) WHERE ",
            tombstone_exception_v140!(),
            ";"
        ),
    },
    Migration {
        version: 141,
        name: "startup_recovered_execution_audit_index",
        // The interruption budget also counts evidence owned by other agents.
        // Index only the kind, without decoding historical payloads on upgrade.
        sql: r#"
CREATE INDEX idx_audit_events_execution_recovered
    ON audit_events(kind) WHERE kind = 'scheduler_execution_recovered';
"#,
    },
    Migration {
        version: 142,
        name: "deletion_resource_handoff",
        sql: include_str!("deletion_resources.sql"),
    },
    Migration {
        version: DEAD_LEGACY_TABLES_RETIREMENT_VERSION,
        name: "retire_dead_legacy_tables",
        sql: r#"
DROP INDEX IF EXISTS event_history_ack_address;
DROP TABLE IF EXISTS input_evidence_ownership_audit;
DROP TABLE IF EXISTS brief_created_linkage_uncertain;
DROP TABLE IF EXISTS scheduler_rollout_command_results;
DROP TABLE IF EXISTS working_memory_deltas_unscoped_legacy;
DROP TABLE IF EXISTS event_history_acks;
"#,
    },
    Migration {
        version: TRANSCRIPT_TOOL_RESULT_REFS_VERSION,
        name: "transcript_tool_result_refs_index",
        // Pure O(log N) DDL + trigger installation: existing historical
        // `transcript_entries` rows are backfilled incrementally in bounded
        // retention passes before `tool_executions` pruning is unlocked.
        sql: r#"
CREATE TABLE IF NOT EXISTS transcript_tool_result_refs (
  tool_execution_id TEXT NOT NULL,
  transcript_entry_id TEXT NOT NULL,
  PRIMARY KEY (tool_execution_id, transcript_entry_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_transcript_tool_result_refs_entry
  ON transcript_tool_result_refs(transcript_entry_id);

CREATE TABLE IF NOT EXISTS transcript_tool_result_refs_backfill (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  cursor_created_at TEXT NOT NULL,
  cursor_evidence_id TEXT NOT NULL,
  upper_created_at TEXT NOT NULL,
  completed INTEGER NOT NULL CHECK (completed IN (0, 1))
);

INSERT OR IGNORE INTO transcript_tool_result_refs_backfill (
  singleton,
  cursor_created_at,
  cursor_evidence_id,
  upper_created_at,
  completed
)
SELECT
  1,
  '',
  '',
  COALESCE(MAX(created_at), ''),
  CASE WHEN MAX(created_at) IS NULL THEN 1 ELSE 0 END
FROM transcript_entries;

CREATE TRIGGER IF NOT EXISTS transcript_tool_result_refs_insert
AFTER INSERT ON transcript_entries
WHEN NEW.kind = 'tool_results'
BEGIN
  INSERT OR IGNORE INTO transcript_tool_result_refs (tool_execution_id, transcript_entry_id)
  SELECT json_extract(ref.value, '$.tool_execution_id'), NEW.evidence_id
  FROM json_each(
    CASE
      WHEN json_valid(NEW.payload_json)
       AND json_type(NEW.payload_json, '$.data.refs') = 'array'
      THEN NEW.payload_json
      ELSE '{"data":{"refs":[]}}'
    END,
    '$.data.refs'
  ) AS ref
  WHERE json_type(ref.value) = 'object'
    AND json_type(ref.value, '$.tool_execution_id') = 'text';
END;

CREATE TRIGGER IF NOT EXISTS transcript_tool_result_refs_update
AFTER UPDATE OF evidence_id, kind, payload_json ON transcript_entries
WHEN OLD.kind = 'tool_results' OR NEW.kind = 'tool_results'
BEGIN
  DELETE FROM transcript_tool_result_refs
  WHERE transcript_entry_id = OLD.evidence_id;
  INSERT OR IGNORE INTO transcript_tool_result_refs (tool_execution_id, transcript_entry_id)
  SELECT json_extract(ref.value, '$.tool_execution_id'), NEW.evidence_id
  FROM json_each(
    CASE
      WHEN NEW.kind = 'tool_results'
       AND json_valid(NEW.payload_json)
       AND json_type(NEW.payload_json, '$.data.refs') = 'array'
      THEN NEW.payload_json
      ELSE '{"data":{"refs":[]}}'
    END,
    '$.data.refs'
  ) AS ref
  WHERE json_type(ref.value) = 'object'
    AND json_type(ref.value, '$.tool_execution_id') = 'text';
END;

CREATE TRIGGER IF NOT EXISTS transcript_tool_result_refs_delete
AFTER DELETE ON transcript_entries
WHEN OLD.kind = 'tool_results'
BEGIN
  DELETE FROM transcript_tool_result_refs
  WHERE transcript_entry_id = OLD.evidence_id;
END;
"#,
    },
    Migration {
        version: RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION,
        name: "cleanup_retired_redundant_receipts",
        // One-time upgrade cleanup of legacy redundant `input_mutation_receipts`
        // dual-writes retired from the hot path by #5497. Keeps all control-flow
        // families, `audit:operator-provider-entry:*` replay-fencing receipts,
        // recent (< 24h) `evidence`/`agent_posture` retry windows,
        // `task_stop_effects` / `dispatch_memory_auto_commands` / unfinished
        // checkpoint nonces, deleting and unfinished-dispatch/open-turn agents
        // (matching `retention.rs` across all families), and fail-closed
        // malformed scopes/timestamps.
        sql: r#"
WITH protected_nonces AS (
  SELECT command_nonce AS nonce FROM task_stop_effects
  UNION
  SELECT result_nonce AS nonce FROM task_stop_effects WHERE result_nonce IS NOT NULL
  UNION
  SELECT CASE
           WHEN json_valid(intent_json) THEN
             CASE
               WHEN json_type(intent_json, '$.result.phase_nonce') = 'text'
               THEN json_extract(intent_json, '$.result.phase_nonce')
             END
         END AS nonce
  FROM task_stop_effects
  WHERE CASE
          WHEN json_valid(intent_json) THEN
            CASE
              WHEN json_type(intent_json, '$.result.phase_nonce') = 'text'
              THEN json_extract(intent_json, '$.result.phase_nonce')
            END
        END IS NOT NULL
  UNION
  SELECT command_nonce AS nonce FROM dispatch_memory_auto_commands
  UNION
  SELECT CASE
           WHEN json_valid(payload_json) THEN
             CASE
               WHEN json_type(payload_json, '$.original_start.command_nonce') = 'text'
               THEN json_extract(payload_json, '$.original_start.command_nonce')
             END
         END AS nonce
  FROM dispatch_memory_checkpoints
  WHERE state != 'done'
    AND CASE
          WHEN json_valid(payload_json) THEN
            CASE
              WHEN json_type(payload_json, '$.original_start.command_nonce') = 'text'
              THEN json_extract(payload_json, '$.original_start.command_nonce')
            END
        END IS NOT NULL
  UNION
  SELECT json_extract(member.value, '$.original.command_nonce') AS nonce
  FROM dispatch_memory_checkpoints AS checkpoint,
       json_each(
         CASE
           WHEN json_valid(checkpoint.payload_json) THEN
             CASE
               WHEN json_type(checkpoint.payload_json, '$.obligation.members') = 'object'
               THEN json_extract(checkpoint.payload_json, '$.obligation.members')
               ELSE '{}'
             END
           ELSE '{}'
         END
       ) AS member
  WHERE checkpoint.state != 'done'
    AND member.type = 'object'
    AND COALESCE(json_type(member.value, '$.original.command_nonce'), '') = 'text'
),
protected_agents AS (
  SELECT agent_id FROM agent_identities WHERE status = 'deleting'
  UNION
  SELECT agent_id FROM agent_deletion_jobs WHERE status != 'completed'
  UNION
  SELECT agent_id FROM dispatch_memory_checkpoints WHERE state != 'done'
  UNION
  SELECT agent_id FROM dispatch_memory_retired_handoffs
  UNION
  SELECT agent_id FROM turn_records WHERE terminal_kind IS NULL
)
DELETE FROM input_mutation_receipts
WHERE (
    (
      family = 'audit'
      AND command_nonce NOT GLOB 'audit:operator-provider-entry:*'
    )
    OR (
      family IN ('evidence', 'agent_posture')
      AND julianday(committed_at) < julianday('now', '-1 day')
    )
  )
  AND command_nonce NOT IN (SELECT nonce FROM protected_nonces)
  AND json_valid(scopes_json)
  AND CASE
        WHEN json_valid(scopes_json) THEN json_type(scopes_json) = 'array'
        ELSE 0
      END
  AND json_array_length(
        CASE
          WHEN json_valid(scopes_json) THEN
            CASE
              WHEN json_type(scopes_json) = 'array' THEN scopes_json
              ELSE '[]'
            END
          ELSE '[]'
        END
      ) > 0
  AND NOT EXISTS (
    SELECT 1
    FROM json_each(
      CASE
        WHEN json_valid(scopes_json) THEN
          CASE
            WHEN json_type(scopes_json) = 'array' THEN scopes_json
            ELSE '[]'
          END
        ELSE '[]'
      END
    ) AS scope_entry
    WHERE scope_entry.type != 'object'
       OR COALESCE(json_type(scope_entry.value, '$.agent_id'), '') != 'text'
       OR json_extract(scope_entry.value, '$.agent_id') IN (SELECT agent_id FROM protected_agents)
  );
"#,
    },
    Migration {
        version: ACP_THINKING_LEVEL_SUPPORT_VERSION,
        name: "acp_thinking_level_support",
        // Extend existing deletion-tracked `acp_model_requests` with nullable
        // `thinking_level` + `thinking_revision`, and extend
        // `acp_profile_model_choices` to cache probed default and per-model
        // thinking-level choices (#5577).
        sql: r#"
ALTER TABLE acp_model_requests ADD COLUMN thinking_level TEXT;
ALTER TABLE acp_model_requests ADD COLUMN thinking_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE acp_profile_model_choices ADD COLUMN thinking_choices_json TEXT;
"#,
    },
    Migration {
        version: AGENT_FORCE_DELETE_AUDITS_VERSION,
        name: "agent_force_delete_audits",
        sql: include_str!("agent_force_delete_audits.sql"),
    },
    Migration {
        version: DELETION_HANDOFF_POLICY_V2_VERSION,
        name: "deletion_handoff_policy_v2",
        sql: "",
    },
    Migration {
        version: PROVIDER_QUOTA_INCIDENT_REKEY_DIAGNOSTICS_VERSION,
        name: "provider_quota_incident_rekey_diagnostics",
        sql: r#"
CREATE TABLE IF NOT EXISTS provider_quota_incident_migration_diagnostics (
  diagnostic_id TEXT PRIMARY KEY,
  legacy_identity_hash TEXT NOT NULL,
  last_model_ref TEXT,
  reason TEXT NOT NULL,
  guidance TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_provider_quota_incident_migration_diagnostics_identity
  ON provider_quota_incident_migration_diagnostics(legacy_identity_hash, created_at);
"#,
    },
    Migration {
        version: PROVIDER_QUOTA_INCIDENT_COLLATERAL_DENIALS_VERSION,
        name: "provider_quota_incident_collateral_denials",
        // The column helper is idempotent for downgrade/re-upgrade paths that
        // retain additive schema while losing its migration record.
        sql: r#"
ALTER TABLE provider_quota_incidents
  ADD COLUMN collateral_denials INTEGER NOT NULL DEFAULT 0
  CHECK (collateral_denials >= 0);
"#,
    },
    Migration {
        version: ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_VERSION,
        name: ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_NAME,
        sql: "",
    },
    Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    },
    Migration {
        version: QUEUE_INJECTION_REQUESTS_VERSION,
        name: QUEUE_INJECTION_REQUESTS_NAME,
        sql: QUEUE_INJECTION_REQUESTS,
    },
    Migration {
        version: WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_VERSION,
        name: WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_NAME,
        sql: "",
    },
    Migration {
        version: MIGRATION_COMPATIBILITY_VERSION,
        name: "migration_backward_compatibility",
        sql: "ALTER TABLE schema_migrations ADD COLUMN backward_compatible INTEGER NOT NULL DEFAULT 0",
    },
    Migration {
        version: WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION,
        name: WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME,
        sql: "",
    },
    Migration {
        version: WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION,
        name: WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME,
        sql: "",
    },
    Migration {
        version: RECENT_EVIDENCE_INDEXES_VERSION,
        name: RECENT_EVIDENCE_INDEXES_NAME,
        sql: "",
    },
    Migration {
        version: INPUT_TRUSTED_OPERATOR_INDEX_VERSION,
        name: INPUT_TRUSTED_OPERATOR_INDEX_NAME,
        sql: "",
    },
    Migration {
        version: TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION,
        name: TOOL_EXECUTIONS_CACHE_HEADER_INDEX_NAME,
        sql: "",
    },
];

pub const DEAD_LEGACY_TABLES_RETIREMENT_VERSION: i64 = 143;
pub const TRANSCRIPT_TOOL_RESULT_REFS_VERSION: i64 = 144;
pub const RETIRED_REDUNDANT_RECEIPTS_CLEANUP_VERSION: i64 = 145;
pub const ACP_THINKING_LEVEL_SUPPORT_VERSION: i64 = 146;
pub const AGENT_FORCE_DELETE_AUDITS_VERSION: i64 = 147;
pub const DELETION_HANDOFF_POLICY_V2_VERSION: i64 = 148;
pub const PROVIDER_QUOTA_INCIDENT_REKEY_DIAGNOSTICS_VERSION: i64 = 149;
pub const PROVIDER_QUOTA_INCIDENT_COLLATERAL_DENIALS_VERSION: i64 = 150;
pub const ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_VERSION: i64 = 151;
pub const ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_NAME: &str = "active_episode_alias_builder_repair";
pub const PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION: i64 = 152;
pub const PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME: &str = "private_identity_partition_collapse";
pub const QUEUE_INJECTION_REQUESTS_VERSION: i64 = 153;
pub const QUEUE_INJECTION_REQUESTS_NAME: &str = "queue_injection_requests";
pub const WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_VERSION: i64 = 154;
const MIGRATION_COMPATIBILITY_VERSION: i64 = 155;
pub const WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_NAME: &str =
    "workspace_usage_active_reference_indexes";
pub const WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION: i64 = 156;
pub const WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME: &str = "workspace_usage_agent_states_indexes";
pub const WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION: i64 = 157;
pub const WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME: &str =
    "workspace_state_execution_root_indexes";
pub const RECENT_EVIDENCE_INDEXES_VERSION: i64 = 158;
pub const RECENT_EVIDENCE_INDEXES_NAME: &str = "recent_evidence_indexes";
pub const INPUT_TRUSTED_OPERATOR_INDEX_VERSION: i64 = 159;
pub const INPUT_TRUSTED_OPERATOR_INDEX_NAME: &str = "input_trusted_operator_index";
pub const TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION: i64 = 160;
pub const TOOL_EXECUTIONS_CACHE_HEADER_INDEX_NAME: &str = "tool_executions_cache_header_index";

/// Durable safe-point injection requests for the pending-queue management
/// API (#5859). A request is an ordering hint only: delivery still goes
/// through the ordinary live-input attachment path, which re-validates queue
/// state, scope, and authority. Rows are keyed per message and retain the
/// turn the request targeted; attachment flips the derived state to
/// `received` via the queue entry status.
const QUEUE_INJECTION_REQUESTS: &str = r#"
CREATE TABLE IF NOT EXISTS queue_injection_requests (
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, message_id)
) WITHOUT ROWID;
"#;

/// Private projections are addressed by agent and business key after v152.
/// The incarnation remains a lifecycle fence, but it must not be used to
/// partition ordinary private data. This preflight reuses the canonical
/// `PRIVATE_TABLES` inventory but only examines addresses actually changed
/// here. In particular an unbound historical seed is not a private projection.
fn migrate_private_identity_partition_collapse(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    let mut violations = Vec::new();

    for &(table, keys) in crate::private_tables::PRIVATE_BUSINESS_KEYS {
        let (_, owner_column) = crate::private_tables::PRIVATE_TABLES
            .iter()
            .find(|(name, _)| *name == table)
            .with_context(|| format!("unknown private table {table}"))?;
        if !table_exists_tx(&transaction, table)? {
            continue;
        }

        let mixed: Vec<String> = transaction
            .prepare(&format!(
                "SELECT {owner_column}, GROUP_CONCAT(DISTINCT identity_incarnation)
                 FROM {table}
                 WHERE identity_incarnation IS NOT NULL
                 GROUP BY {owner_column}
                 HAVING COUNT(DISTINCT identity_incarnation) > 1
                 ORDER BY {owner_column}
                 LIMIT 8"
            ))?
            .query_map([], |row| {
                Ok(format!(
                    "{}(incarnations={})",
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for owner in mixed {
            violations.push(format!("{table}: mixed generations for {owner}"));
        }

        let wrong_generation: Vec<String> = transaction
            .prepare(&format!(
                "SELECT {owner_column}, identity_incarnation
                 FROM {table} AS private_row
                 WHERE NOT EXISTS (
                     SELECT 1
                     FROM agent_identities AS identity
                     WHERE identity.agent_id = private_row.{owner_column}
                       AND CASE WHEN json_type(identity.payload_json,'$.incarnation') IS NULL THEN 1
                                WHEN json_type(identity.payload_json,'$.incarnation')='integer'
                                THEN json_extract(identity.payload_json,'$.incarnation') END
                           = private_row.identity_incarnation
                       AND private_row.identity_incarnation > 0
                   )
                 ORDER BY {owner_column}, identity_incarnation
                 LIMIT 8"
            ))?
            .query_map([], |row| {
                Ok(format!(
                    "{}(incarnation={})",
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?
                        .map_or_else(|| "NULL".into(), |value| value.to_string())
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for owner in wrong_generation {
            violations.push(format!(
                "{table}: orphaned or wrong-generation row for {owner}"
            ));
        }
        if transaction.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM {table}
                          GROUP BY {keys} HAVING COUNT(*) > 1)"
            ),
            [],
            |row| row.get::<_, bool>(0),
        )? {
            violations.push(format!("{table}: conflicting ({keys}) keys"));
        }
    }

    let has_sequences = table_exists_tx(&transaction, "runtime_sequences")?;
    if has_sequences {
        // Strip only the first separator: agent IDs can themselves contain
        // colons. Stage both domains to avoid transient primary key collisions
        // when an old scope key happens to be another owner's new key.
        transaction.execute_batch(
            "CREATE TEMP TABLE private_birth_v152 AS
               SELECT domain,scope_key,last_value,
                      substr(scope_key,instr(scope_key,':')+1) AS agent_id
               FROM runtime_sequences WHERE domain IN ('task_birth','input_evidence_birth');",
        )?;
        let invalid: Option<String> = transaction
            .query_row(
                "SELECT s.scope_key FROM private_birth_v152 s
             WHERE NOT EXISTS (
               SELECT 1 FROM agent_identities i WHERE i.agent_id=s.agent_id
                 AND s.scope_key=(CASE
                   WHEN json_type(i.payload_json,'$.incarnation') IS NULL THEN 1
                   WHEN json_type(i.payload_json,'$.incarnation')='integer'
                     AND json_extract(i.payload_json,'$.incarnation')>0
                   THEN json_extract(i.payload_json,'$.incarnation') END)||':'||i.agent_id)
             LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(key) = invalid {
            violations.push(format!(
                "runtime_sequences: orphaned or wrong-generation birth key {key}"
            ));
        }
        if transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM private_birth_v152 GROUP BY domain,agent_id HAVING COUNT(*)>1)",
            [], |row| row.get::<_, bool>(0),
        )? {
            violations.push("runtime_sequences: conflicting birth keys".into());
        }
    }

    if !violations.is_empty() {
        bail!(
            "cannot collapse private identity partitions at migration v{}: {}; \
             no schema changes were applied; repair or purge the affected private rows \
             and retry",
            migration.version,
            violations.join("; ")
        );
    }

    if has_sequences {
        transaction.execute_batch(
            "DELETE FROM runtime_sequences WHERE domain IN ('task_birth','input_evidence_birth');
             INSERT INTO runtime_sequences(domain,scope_key,last_value)
               SELECT domain,agent_id,last_value FROM private_birth_v152;
             DROP TABLE private_birth_v152;",
        )?;
    }
    for table in [
        "task_domain_current",
        "work_domain_current",
        "scheduling_domain_current",
    ] {
        if table_exists_tx(&transaction, table)? {
            transaction.execute_batch(&format!(
                "CREATE TABLE {table}_v152 (
                   agent_id TEXT NOT NULL PRIMARY KEY,
                   revision INTEGER NOT NULL CHECK(revision>0),
                   coverage_json TEXT NOT NULL
                 );
                 INSERT INTO {table}_v152 SELECT agent_id,revision,coverage_json FROM {table};
                 DROP TABLE {table};
                 ALTER TABLE {table}_v152 RENAME TO {table};"
            ))?;
        }
    }
    if table_exists_tx(&transaction, "work_domain_wait_edges")? {
        transaction.execute_batch(
            "CREATE TABLE work_domain_wait_edges_v152 (
                agent_id TEXT NOT NULL,
                edge_kind TEXT NOT NULL CHECK(edge_kind IN ('turn','task','trigger')),
                source_id TEXT NOT NULL,
                wait_id TEXT NOT NULL,
                availability TEXT NOT NULL CHECK(availability IN ('present','pruned')),
                revision INTEGER NOT NULL CHECK(revision > 0),
                PRIMARY KEY(agent_id,edge_kind,source_id,wait_id)
             );
             INSERT INTO work_domain_wait_edges_v152
               SELECT agent_id,edge_kind,source_id,wait_id,availability,revision
               FROM work_domain_wait_edges;
             DROP TABLE work_domain_wait_edges;
             ALTER TABLE work_domain_wait_edges_v152 RENAME TO work_domain_wait_edges;
             CREATE INDEX idx_work_domain_wait_edges_wait ON work_domain_wait_edges(agent_id,wait_id);"
        )?;
    }
    if table_exists_tx(&transaction, "work_domain_result_heads")? {
        transaction.execute_batch(
            "CREATE TABLE work_domain_result_heads_v152 (
                agent_id TEXT NOT NULL,
                work_item_id TEXT NOT NULL,
                revision INTEGER NOT NULL CHECK(revision > 0),
                head_json TEXT NOT NULL,
                PRIMARY KEY(agent_id,work_item_id)
             );
             INSERT INTO work_domain_result_heads_v152
               SELECT agent_id,work_item_id,revision,head_json FROM work_domain_result_heads;
             DROP TABLE work_domain_result_heads;
             ALTER TABLE work_domain_result_heads_v152 RENAME TO work_domain_result_heads;",
        )?;
    }
    for (table, families, storage) in [
        ("work_prune_tombstones", "'work','wait','frame'", ""),
        (
            "scheduling_prune_tombstones",
            "'timer','timer_wake','external_trigger'",
            "",
        ),
        (
            "current_read_prune_tombstones",
            "'queue','event'",
            " WITHOUT ROWID",
        ),
    ] {
        if table_exists_tx(&transaction, table)? {
            collapse_prune_tombstones(&transaction, table, families, storage)?;
        }
    }
    if table_exists_tx(&transaction, "current_read_prune_tombstones")? {
        transaction.execute_batch(
            "CREATE INDEX idx_current_read_prune_tombstones_scope_revision
             ON current_read_prune_tombstones(agent_id,prune_revision);",
        )?;
    }
    if table_exists_tx(&transaction, "task_prune_tombstones")? {
        transaction.execute_batch(
            "CREATE TABLE task_prune_tombstones_v152 (
               agent_id TEXT NOT NULL,
               family TEXT NOT NULL CHECK (family IN ('task','result_settlement')),
               record_id TEXT NOT NULL,
               prune_revision INTEGER NOT NULL
                 CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
               reply_message_id TEXT,
               parent_turn_id TEXT,
               CHECK (family = 'task' OR (reply_message_id IS NULL AND parent_turn_id IS NULL)),
               PRIMARY KEY (agent_id, family, record_id)
             );
             INSERT INTO task_prune_tombstones_v152
             SELECT agent_id,family,record_id,prune_revision,reply_message_id,parent_turn_id
             FROM task_prune_tombstones;
             DROP TABLE task_prune_tombstones;
             ALTER TABLE task_prune_tombstones_v152 RENAME TO task_prune_tombstones;
             CREATE INDEX idx_task_prune_tombstones_family_record
               ON task_prune_tombstones(family, record_id);
             CREATE INDEX idx_task_prune_tombstones_reply
               ON task_prune_tombstones(agent_id, reply_message_id)
               WHERE family = 'task' AND reply_message_id IS NOT NULL;
             CREATE INDEX idx_task_prune_tombstones_parent_turn
               ON task_prune_tombstones(agent_id, parent_turn_id)
               WHERE family = 'task' AND parent_turn_id IS NOT NULL;",
        )?;
    }
    record_migration(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn collapse_prune_tombstones(
    transaction: &Transaction<'_>,
    table: &str,
    families: &str,
    storage: &str,
) -> Result<()> {
    transaction.execute_batch(&format!(
        "CREATE TABLE {table}_v152 (
           agent_id TEXT NOT NULL,
           family TEXT NOT NULL CHECK (family IN ({families})),
           record_id TEXT NOT NULL,
           prune_revision INTEGER NOT NULL
             CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
           PRIMARY KEY (agent_id,family,record_id)
         ){storage};
         INSERT INTO {table}_v152(agent_id,family,record_id,prune_revision)
         SELECT agent_id,family,record_id,prune_revision FROM {table};
         DROP TABLE {table};
         ALTER TABLE {table}_v152 RENAME TO {table};
         CREATE INDEX idx_{table}_typed_id ON {table}(family,record_id);"
    ))?;
    Ok(())
}

pub const RETIRED_DEAD_LEGACY_TABLES: &[&str] = &[
    "input_evidence_ownership_audit",
    "brief_created_linkage_uncertain",
    "scheduler_rollout_command_results",
    "working_memory_deltas_unscoped_legacy",
    "event_history_acks",
];

// Snapshot ordering hints at admission, while the Message is still available.
// In particular, losing a Message later must not erase its TaskRejoin barrier.
// This table cannot be used to prove an input's source or its authority.
const PENDING_QUEUE_DISPATCH_ORDER: &str = r#"
CREATE TABLE queue_dispatch_order (
    agent_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    message_seq INTEGER,
    created_at TEXT NOT NULL,
    task_rejoin INTEGER NOT NULL,
    operator_barrier INTEGER NOT NULL,
    operator_label INTEGER NOT NULL,
    recovery_owner TEXT,
    result_scanner INTEGER NOT NULL,
    lineage_root TEXT,
    PRIMARY KEY (agent_id, message_id)
) WITHOUT ROWID;

CREATE VIEW queue_dispatch_order_source AS
WITH sources AS (
    SELECT agent_id, message_id, message_seq, created_at, kind,
           CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END AS src
    FROM messages WHERE message_id = evidence_id
), roles AS (
    SELECT *,
           kind='internal_followup'
             AND COALESCE(json_extract(src,'$.delivery_surface')='runtime_system',0)
             AND COALESCE(json_extract(src,'$.admission_context')='runtime_owned',0)
             AS runtime_followup,
           COALESCE(COALESCE(json_extract(src,'$.authority_class'),
                             json_extract(src,'$.trust'))
                    IN ('operator_instruction','trusted_operator'),0)
             AS operator_label,
           CASE WHEN json_extract(src,'$.origin.kind')='system'
                THEN json_extract(src,'$.origin.subsystem') END AS subsystem
    FROM sources
), hints AS (
    SELECT *,
           runtime_followup AND COALESCE(subsystem='task_result_recovery',0) AS result_scanner,
           CASE WHEN runtime_followup AND subsystem='model_lineage_recovery'
                  AND json_type(src,'$.metadata.provider_recovery.root_message_id')='text'
                THEN json_extract(src,'$.metadata.provider_recovery.root_message_id') END AS lineage_root
    FROM roles
)
SELECT agent_id, message_id, message_seq, created_at,
       COALESCE(json_extract(src,'$.delivery_surface')='task_rejoin',0) AS task_rejoin,
       operator_label AND NOT (
           runtime_followup
           AND COALESCE(json_type(src,'$.routing_context') <> 'null',0)
           AND json_type(src,'$.metadata.agent_message_delivery') IS NOT NULL
       ) AS operator_barrier,
       operator_label,
       CASE WHEN (result_scanner OR lineage_root IS NOT NULL)
              AND json_type(src,'$.work_item_id')='text'
            THEN json_extract(src,'$.work_item_id') END AS recovery_owner,
       result_scanner, lineage_root
FROM hints;

INSERT INTO queue_dispatch_order
SELECT m.*
FROM queue_entries q JOIN queue_dispatch_order_source m
  ON m.agent_id=q.agent_id AND m.message_id=q.message_id
WHERE q.status IN ('queued','interrupted');

CREATE TRIGGER queue_dispatch_order_insert AFTER INSERT ON queue_entries
WHEN NEW.status IN ('queued','interrupted')
BEGIN
    INSERT OR IGNORE INTO queue_dispatch_order
    SELECT *
    FROM queue_dispatch_order_source
    WHERE message_id=NEW.message_id AND agent_id=NEW.agent_id;
END;

CREATE TRIGGER queue_dispatch_order_update AFTER UPDATE OF status ON queue_entries
WHEN OLD.status NOT IN ('queued','interrupted')
 AND NEW.status IN ('queued','interrupted')
BEGIN
    INSERT OR IGNORE INTO queue_dispatch_order
    SELECT *
    FROM queue_dispatch_order_source
    WHERE message_id=NEW.message_id AND agent_id=NEW.agent_id;
END;

CREATE TRIGGER queue_dispatch_order_finish AFTER UPDATE OF status ON queue_entries
WHEN NEW.status NOT IN ('queued','interrupted')
BEGIN
    DELETE FROM queue_dispatch_order WHERE message_id=OLD.message_id AND agent_id=OLD.agent_id;
END;

CREATE TRIGGER queue_dispatch_order_delete AFTER DELETE ON queue_entries
BEGIN
    DELETE FROM queue_dispatch_order WHERE message_id=OLD.message_id AND agent_id=OLD.agent_id;
END;
"#;

pub const SHADOW_QUALIFICATION_RETIREMENT_VERSION: i64 = 133;
pub const RETIRE_SHADOW_QUALIFICATION_TABLES_NAME: &str = "retire_shadow_qualification_tables";
pub const STORAGE_DOMAINS_RETIREMENT_VERSION: i64 = 134;
pub const RETIRE_STORAGE_DOMAINS_NAME: &str = "retire_storage_domains";

pub const RETIRED_SHADOW_QUALIFICATION_VIEWS: &[&str] = &["input_evidence_seed_membership"];

pub const RETIRED_SHADOW_QUALIFICATION_TABLES: &[&str] = &[
    // InputEvidence (12)
    "input_evidence_current",
    "input_evidence_seed_recovery_current",
    "input_evidence_execution_seed_source_recovery",
    "input_evidence_execution_seed_sources",
    "input_evidence_execution_current_sources",
    "input_evidence_execution_seed_work",
    "input_evidence_execution_current_work",
    "input_evidence_seed_attempt_turns",
    "input_evidence_eligibility",
    "input_evidence_captures",
    "input_query_birth_members",
    "input_query_birth_cursors",
    // CurrentRead (2)
    "current_read_qualification",
    "current_read_revisions",
    // Work (4)
    "work_domain_seed_recovery_current",
    "work_domain_records",
    "work_domain_eligibility",
    "work_domain_captures",
    // Scheduling (7)
    "scheduling_seed_recovery_current",
    "scheduling_domain_records",
    "scheduling_domain_captures",
    "scheduling_import_inventory",
    "scheduling_fixed_members",
    "scheduling_fixed_manifests",
    "scheduling_domain_eligibility",
    // Task (24)
    "task_domain_seed_recovery_current",
    "task_domain_import_inventory",
    "task_domain_eligibility",
    "task_domain_captures",
    "task_domain_records",
    "task_message_sources",
    "task_message_order_headers",
    "task_message_source_inventory",
    "task_output_current_input_relations",
    "task_output_fixed_input_prunes",
    "task_query_task_members",
    "task_query_task_births",
    "task_query_birth_cursors",
    "task_query_task_inventory",
    "task_query_fixed_input_members",
    "task_query_fixed_messages",
    "task_query_fixed_results",
    "task_query_fixed_tasks",
    "task_query_fixed_manifests",
    "task_status_fixed_controls",
    "task_status_fixed_delegations",
    "task_status_source_inventory",
    "task_status_control_sources",
    "task_status_delegation_sources",
];

fn retire_storage_domains(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "storage_domains")? {
        bail!(
            "cannot retire storage_domains at migration v{STORAGE_DOMAINS_RETIREMENT_VERSION}: \
             storage_domains table is missing prior to retirement"
        );
    }
    let incomplete: Vec<String> = {
        let mut statement = transaction.prepare(
            "SELECT domain, import_status, canonical_source
             FROM storage_domains
             WHERE import_status != 'complete' OR canonical_source != 'db'
             ORDER BY domain
             LIMIT 18",
        )?;
        let rows = statement.query_map([], |row| {
            let domain: String = row.get(0)?;
            let status: String = row.get(1)?;
            let source: String = row.get(2)?;
            Ok(format!("{domain}(status={status},source={source})"))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !incomplete.is_empty() {
        bail!(
            "cannot retire storage_domains at migration v{STORAGE_DOMAINS_RETIREMENT_VERSION}: \
             incomplete or non-db cutover rows remain: {}; start the runtime on a pre-v{STORAGE_DOMAINS_RETIREMENT_VERSION} \
             release to finish legacy storage cutover before upgrading",
            incomplete.join(", ")
        );
    }
    if table_exists_tx(transaction, "episode_continuity_seeds")? {
        let unsealed_seeds: i64 = if table_exists_tx(transaction, "episode_continuity_imports")? {
            transaction.query_row(
                "SELECT COUNT(*)
                 FROM episode_continuity_seeds s
                 WHERE s.import_required = 1
                   AND NOT EXISTS (
                     SELECT 1 FROM episode_continuity_imports i WHERE i.seed_id = s.seed_id
                   )",
                [],
                |row| row.get(0),
            )?
        } else {
            transaction.query_row(
                "SELECT COUNT(*) FROM episode_continuity_seeds WHERE import_required = 1",
                [],
                |row| row.get(0),
            )?
        };
        if unsealed_seeds > 0 {
            bail!(
                "cannot retire storage_domains at migration v{STORAGE_DOMAINS_RETIREMENT_VERSION}: \
                 unsealed legacy episode continuity import seeds remain (count={unsealed_seeds}); \
                 start the runtime on a pre-v{STORAGE_DOMAINS_RETIREMENT_VERSION} release to seal legacy \
                 episode continuity imports before upgrading"
            );
        }
    }
    transaction.execute_batch(
        "DROP INDEX IF EXISTS idx_storage_domains_import_status;
         DROP TABLE storage_domains;",
    )?;
    Ok(())
}

const CANONICAL_TASK_OWNERSHIP_SCHEMA: &str = r#"
ALTER TABLE input_evidence_prune_tombstones ADD COLUMN related_turn_id TEXT
  CHECK (related_turn_id IS NULL OR family='transcript');
CREATE INDEX idx_input_evidence_prune_transcript_turn
  ON input_evidence_prune_tombstones(agent_id, identity_incarnation, related_turn_id, record_id)
  WHERE family='transcript' AND related_turn_id IS NOT NULL;

CREATE INDEX idx_messages_task_output_source
  ON messages(agent_id, identity_incarnation,
    CASE WHEN json_valid(payload_json) THEN
      CASE WHEN json_extract(payload_json,'$.origin.kind')='task'
        AND json_type(payload_json,'$.metadata.task_id')='text'
        THEN json_extract(payload_json,'$.metadata.task_id') END
    END,
    (kind='task_result'), message_seq DESC, created_at DESC, message_id DESC, evidence_id ASC)
  WHERE input_evidence_revision>0 AND CASE WHEN json_valid(payload_json) THEN
    CASE WHEN json_extract(payload_json,'$.origin.kind')='task'
      AND json_type(payload_json,'$.metadata.task_id')='text'
      THEN json_extract(payload_json,'$.metadata.task_id') END
  END IS NOT NULL;

ALTER TABLE tasks ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE tasks ADD COLUMN task_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (task_publication_revision IS NULL)
     AND (task_publication_revision IS NULL OR
          (typeof(task_publication_revision) = 'integer' AND task_publication_revision > 0)));
ALTER TABLE tasks ADD COLUMN task_birth_seq INTEGER
  CHECK (task_birth_seq IS NULL OR
         (identity_incarnation IS NOT NULL AND typeof(task_birth_seq) = 'integer' AND task_birth_seq > 0));
CREATE INDEX idx_tasks_task_scope ON tasks(owner_agent_id, identity_incarnation);
CREATE INDEX idx_tasks_task_birth
  ON tasks(owner_agent_id, identity_incarnation, task_birth_seq) WHERE task_birth_seq IS NOT NULL;

ALTER TABLE task_result_settlements ADD COLUMN identity_incarnation INTEGER
  CHECK (identity_incarnation IS NULL OR (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0));
ALTER TABLE task_result_settlements ADD COLUMN task_publication_revision INTEGER
  CHECK ((identity_incarnation IS NULL) = (task_publication_revision IS NULL)
     AND (task_publication_revision IS NULL OR
          (typeof(task_publication_revision) = 'integer' AND task_publication_revision > 0)));
CREATE INDEX idx_task_result_settlements_task_scope
  ON task_result_settlements(agent_id, identity_incarnation);

CREATE TABLE task_prune_tombstones (
  agent_id TEXT NOT NULL,
  identity_incarnation INTEGER NOT NULL
    CHECK (typeof(identity_incarnation) = 'integer' AND identity_incarnation > 0),
  family TEXT NOT NULL CHECK (family IN ('task', 'result_settlement')),
  record_id TEXT NOT NULL,
  prune_revision INTEGER NOT NULL
    CHECK (typeof(prune_revision) = 'integer' AND prune_revision > 0),
  reply_message_id TEXT,
  parent_turn_id TEXT,
  CHECK (family = 'task' OR (reply_message_id IS NULL AND parent_turn_id IS NULL)),
  PRIMARY KEY (agent_id, identity_incarnation, family, record_id)
);
CREATE INDEX idx_task_prune_tombstones_family_record ON task_prune_tombstones(family, record_id);
CREATE INDEX idx_task_prune_tombstones_reply
  ON task_prune_tombstones(agent_id, identity_incarnation, reply_message_id)
  WHERE family = 'task' AND reply_message_id IS NOT NULL;
CREATE INDEX idx_task_prune_tombstones_parent_turn
  ON task_prune_tombstones(agent_id, identity_incarnation, parent_turn_id)
  WHERE family = 'task' AND parent_turn_id IS NOT NULL;
"#;

pub fn ensure_migration_table(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
  version INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS schema_migration_baselines (
  baseline_id TEXT PRIMARY KEY,
  source_version INTEGER NOT NULL,
  target_version INTEGER NOT NULL,
  covered_versions_json TEXT NOT NULL,
  schema_fingerprint TEXT NOT NULL,
  applied_at TEXT NOT NULL
);
"#,
    )?;
    Ok(())
}

pub fn apply_release_baseline(connection: &mut Connection) -> Result<()> {
    let current_version = current_schema_version(connection)?;
    if current_version != PUBLISHED_MIGRATION_FLOOR {
        bail!(
            "release baseline {} requires schema version {}, found {}",
            RELEASE_BASELINE_ID,
            PUBLISHED_MIGRATION_FLOOR,
            current_version
        );
    }

    let final_schema = release_baseline_final_schema()?;
    let transaction = begin_migration_transaction(connection)?;
    for migration in MIGRATIONS.iter().filter(|migration| {
        migration.version > PUBLISHED_MIGRATION_FLOOR && migration.version <= 30
    }) {
        apply_migration_transaction(&transaction, migration, unexpected_runtime_backfill)?;
    }
    for sql in final_schema {
        transaction.execute_batch(sql)?;
    }
    ensure_execution_protocol_authority_columns(&transaction)?;
    transaction.execute_batch(
        r#"
INSERT INTO scheduler_protocol_config (
  config_id, protocol_mode, config_revision, latest_preflight_revision, updated_at
) VALUES (1, 'authoritative', 1, 0, CURRENT_TIMESTAMP);

INSERT INTO scheduler_rollout_retirement (
  retirement_id, retired_schema_revision, reason, retired_at
) VALUES (
  1, 40,
  'production scheduler authority no longer reads rollout metadata',
  CURRENT_TIMESTAMP
);
"#,
    )?;
    let wait_trigger_identity = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 43)
        .context("missing wait trigger identity migration")?;
    apply_wait_trigger_identity_transaction(&transaction, wait_trigger_identity)?;
    backfill_wait_condition_payload_columns(&transaction)?;
    backfill_work_item_recheck_columns(&transaction)?;
    let wait_owner_uniqueness = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 44)
        .context("missing wait owner uniqueness migration")?;
    apply_wait_unresolved_owner_uniqueness_transaction(&transaction, wait_owner_uniqueness)?;
    let wait_protocol_cutover = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 45)
        .context("missing wait protocol cutover migration")?;
    apply_wait_protocol_cutover_transaction(&transaction, wait_protocol_cutover)?;

    let applied_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    for migration in MIGRATIONS.iter().filter(|migration| {
        migration.version > 30 && migration.version <= RELEASE_BASELINE_SCHEMA_TARGET
    }) {
        transaction.execute(
            "INSERT INTO schema_migrations (version, name, applied_at)
             VALUES (?1, ?2, ?3)",
            (migration.version, migration.name, &applied_at),
        )?;
    }
    let fingerprint = schema_fingerprint(&transaction)?;
    let covered_versions =
        (PUBLISHED_MIGRATION_FLOOR + 1..=RELEASE_BASELINE_TARGET).collect::<Vec<_>>();
    transaction.execute(
        "INSERT INTO schema_migration_baselines (
           baseline_id, source_version, target_version, covered_versions_json,
           schema_fingerprint, applied_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (
            RELEASE_BASELINE_ID,
            PUBLISHED_MIGRATION_FLOOR,
            RELEASE_BASELINE_TARGET,
            serde_json::to_string(&covered_versions)?,
            fingerprint,
            applied_at,
        ),
    )?;
    transaction.commit()?;
    Ok(())
}

// Only immutable SQL derived from the compiled migration set is shared, never a
// connection or a target database's migration state. Failed builds stay retryable.
struct ReleaseBaselineSchema {
    schema: OnceLock<Vec<String>>,
    initialization: Mutex<()>,
}

impl ReleaseBaselineSchema {
    const fn new() -> Self {
        Self {
            schema: OnceLock::new(),
            initialization: Mutex::new(()),
        }
    }

    fn get_or_build(&self, build: impl FnOnce() -> Result<Vec<String>>) -> Result<&[String]> {
        if let Some(schema) = self.schema.get() {
            return Ok(schema);
        }
        let _initialization = self
            .initialization
            .lock()
            .map_err(|_| anyhow::anyhow!("release baseline schema initialization poisoned"))?;
        if let Some(schema) = self.schema.get() {
            return Ok(schema);
        }
        let schema = build()?;
        Ok(self.schema.get_or_init(|| schema))
    }
}

fn release_baseline_final_schema() -> Result<&'static [String]> {
    static SCHEMA: ReleaseBaselineSchema = ReleaseBaselineSchema::new();
    SCHEMA.get_or_build(build_release_baseline_final_schema)
}

fn build_release_baseline_final_schema() -> Result<Vec<String>> {
    let mut scratch = Connection::open_in_memory()?;
    ensure_migration_table(&scratch)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 30)
    {
        apply_migration(&mut scratch, migration, unexpected_runtime_backfill)?;
    }
    let before = schema_object_keys(&scratch)?;
    for migration in MIGRATIONS.iter().filter(|migration| {
        migration.version > 30 && migration.version <= RELEASE_BASELINE_SCHEMA_TARGET
    }) {
        apply_migration(&mut scratch, migration, unexpected_runtime_backfill)?;
    }

    let mut statement = scratch.prepare(
        "SELECT type, name, sql
         FROM sqlite_master
         WHERE sql IS NOT NULL
           AND name NOT LIKE 'sqlite_%'
         ORDER BY
           CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 WHEN 'trigger' THEN 2 ELSE 3 END,
           name",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(object_type, name, sql)| {
            (!before.contains(&(object_type, name))).then_some(sql)
        })
        .collect())
}

#[cfg(test)]
mod migration_transaction_tests;
#[cfg(test)]
mod release_baseline_schema_tests;
#[cfg(test)]
mod turn_activation_attachments_tests;

fn schema_object_keys(connection: &Connection) -> Result<BTreeSet<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT type, name
         FROM sqlite_master
         WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'",
    )?;
    let keys = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(keys)
}

pub fn schema_fingerprint(connection: &Connection) -> Result<String> {
    let mut statement = connection.prepare(
        "SELECT type, name, sql
         FROM sqlite_master
         WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
         ORDER BY type, name",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(format!(
                "{}\n{}\n{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(content_hash(&rows.join("\n")))
}

// Legacy databases that predate the messages table must still migrate: the
// anchor index only applies when message evidence exists, mirroring the
// guarded messages indexes in turn_replay_source_index.
fn migrate_messages_trusted_operator_anchor_index(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    if table_exists_tx(&transaction, "messages")? {
        transaction.execute_batch(migration.sql)?;
    }
    record_migration(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

fn migrate_agent_template_remote_source_retry_deadline(
    connection: &mut Connection,
    migration: &Migration,
) -> Result<()> {
    let transaction = begin_migration_transaction(connection)?;
    if table_exists_tx(&transaction, "agent_template_remote_source_syncs")? {
        let columns = transaction
            .prepare("PRAGMA table_info(agent_template_remote_source_syncs)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns.iter().any(|column| column == "next_retry_at") {
            transaction.execute_batch(
                "ALTER TABLE agent_template_remote_source_syncs \
                 ADD COLUMN next_retry_at TEXT",
            )?;
        }
        if !columns.iter().any(|column| column == "retry_count") {
            transaction.execute_batch(
                "ALTER TABLE agent_template_remote_source_syncs \
                 ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_agent_template_remote_source_syncs_retry \
             ON agent_template_remote_source_syncs(next_retry_at, retry_count)",
        )?;
    }
    record_migration(&transaction, migration)?;
    transaction.commit()?;
    Ok(())
}

/// Runtime-owned domain qualifications performed during a storage upgrade.
#[derive(Debug, Clone, Copy)]
pub enum RuntimeBackfill<'a> {
    EpisodeContinuity,
    InputEvidence,
    WorkDomain,
    CanonicalWorkOwnership,
    CanonicalSchedulingOwnership,
    TaskDomain,
    Scheduling,
    CanonicalCurrentReadOwnership,
    CanonicalInputEvidenceOwnership,
    CanonicalTaskOwnership,
    RepairInputEvidenceOwnership,
    ActiveEpisodeAliasBuilderRepair,
    RetireShadowQualificationTables(&'a V133Progress),
    DispatchMemory,
}

pub type ApplyRuntimeBackfill = fn(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>;

fn unexpected_runtime_backfill(_: &Transaction<'_>, backfill: RuntimeBackfill<'_>) -> Result<()> {
    bail!("release baseline unexpectedly requires runtime backfill {backfill:?}")
}

pub fn apply_migration(
    connection: &mut Connection,
    migration: &Migration,
    runtime_backfill: impl FnOnce(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
) -> Result<()> {
    apply_migration_observed(connection, migration, runtime_backfill).map(|_| ())
}

fn apply_migration_observed(
    connection: &mut Connection,
    migration: &Migration,
    runtime_backfill: impl FnOnce(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
) -> Result<bool> {
    let existing_name: Option<String> = connection
        .query_row(
            "SELECT name FROM schema_migrations WHERE version = ?1",
            [migration.version],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing_name) = existing_name {
        if existing_name != migration.name {
            bail!(
                "runtime db migration {} name mismatch: expected {}, found {}",
                migration.version,
                migration.name,
                existing_name
            );
        }
        return Ok(false);
    }
    let started = Instant::now();
    tracing::info!(
        migration_version = migration.version,
        migration_name = migration.name,
        "starting runtime database migration"
    );
    if migration.name == RETIRE_SHADOW_QUALIFICATION_TABLES_NAME {
        return shadow_retirement::apply(connection, migration, runtime_backfill, started)
            .map(|()| true);
    }
    let result = (|| {
        if migration.name == "scheduler_lifecycle_owners" {
            return migrate_scheduler_lifecycle_owners(connection, migration);
        }
        if migration.name == "scheduler_internal_followup_admission" {
            return migrate_scheduler_internal_followup_admission(connection, migration);
        }
        if migration.name == "wait_trigger_identity" {
            return migrate_wait_trigger_identity(connection, migration);
        }
        if migration.name == "wait_unresolved_owner_uniqueness" {
            return migrate_wait_unresolved_owner_uniqueness(connection, migration);
        }
        if migration.name == "wait_protocol_cutover" {
            return migrate_wait_protocol_cutover(connection, migration);
        }
        if migration.name == "drop_retired_scheduler_schema" {
            return migrate_retired_scheduler_schema(connection, migration);
        }
        if migration.name == "messages_trusted_operator_anchor_index" {
            return migrate_messages_trusted_operator_anchor_index(connection, migration);
        }
        if migration.name == "agent_template_remote_source_retry_deadline" {
            return migrate_agent_template_remote_source_retry_deadline(connection, migration);
        }
        if migration.name == "acp_thinking_level_support" {
            return migrate_acp_thinking_level_support(connection, migration);
        }
        if migration.name == "deletion_handoff_policy_v2" {
            return migrate_deletion_handoff_policy_v2(connection, migration);
        }
        if migration.name == "provider_quota_incident_collateral_denials" {
            return migrate_provider_quota_incident_collateral_denials(connection, migration);
        }
        if migration.name == PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME {
            return migrate_private_identity_partition_collapse(connection, migration);
        }

        let transaction = begin_migration_transaction(connection)?;
        apply_migration_transaction(&transaction, migration, runtime_backfill)?;
        transaction.commit()?;
        Ok(())
    })();
    let duration_ms = started.elapsed().as_millis();
    match &result {
        Ok(()) if migration.version == 130 => tracing::info!(
            migration_version = migration.version,
            migration_name = migration.name,
            duration_ms,
            committed = true,
            "finished runtime database migration"
        ),
        Ok(()) => tracing::info!(
            migration_version = migration.version,
            migration_name = migration.name,
            duration_ms,
            "finished runtime database migration"
        ),
        Err(error) => tracing::error!(
            migration_version = migration.version,
            migration_name = migration.name,
            duration_ms,
            %error,
            "runtime database migration failed"
        ),
    }
    result.map(|()| true)
}

fn apply_migration_transaction(
    transaction: &Transaction<'_>,
    migration: &Migration,
    runtime_backfill: impl FnOnce(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
) -> Result<()> {
    if migration.name == "retire_work_item_in_flight" {
        // Some historical layouts have no wait table. Treat that as no wait
        // evidence without creating a partial wait schema in the database.
        let waits = if table_exists_tx(transaction, "wait_conditions")? {
            "SELECT wait_condition_id, agent_id, work_item_id, status, created_at FROM main.wait_conditions"
        } else {
            "SELECT NULL AS wait_condition_id, NULL AS agent_id, NULL AS work_item_id,
                    NULL AS status, NULL AS created_at WHERE 0"
        };
        transaction.execute_batch(&format!(
            "CREATE TEMP VIEW work_item_in_flight_migration_waits AS {waits};"
        ))?;
    }
    if migration.name == "strict_runtime_sequences" {
        repair_runtime_sequence_duplicates(transaction)?;
    }
    if migration.name == "canonical_work_item_focus" {
        preflight_work_item_focus(transaction)?;
        migrate_work_item_focus(transaction)?;
    }
    if migration.name == "execution_protocol_authority" {
        ensure_execution_protocol_authority_columns(transaction)?;
    }
    if migration.name == "brief_created_event_linkage" {
        ensure_brief_created_event_linkage_schema(transaction)?;
    }
    if migration.name == "observer_sync_event_verification_proof" {
        ensure_observer_sync_event_verification_proof_schema(transaction)?;
    }
    if migration.name == "turn_owner_identity" {
        ensure_turn_owner_identity_schema(transaction)?;
    }
    if migration.name == "turn_content_deletion" {
        ensure_turn_content_deletion_schema(transaction)?;
    }
    if migration.name == "retire_destructive_operation_scheduler" {
        retire_destructive_operation_fences(transaction)?;
    }
    if migration.name == "conversation_read_model_phase1" {
        ensure_conversation_read_model_phase1_schema(transaction)?;
    }
    if migration.name == "conversation_input_assignment_repair" {
        repair_conversation_input_assignments(transaction)?;
    }
    if migration.name == OBSERVER_SYNC_LEGACY_RECONCILE_NAME {
        repair_orphaned_conversation_input_assignments(transaction)?;
        reconcile_legacy_archived_identities(transaction)?;
    }
    if migration.name == TURN_REPLAY_SOURCE_INDEX_NAME {
        ensure_turn_replay_source_index_schema(transaction)?;
    }
    if migration.name == "authentication_login_verifier" {
        ensure_authentication_login_verifier_schema(transaction)?;
    }
    if migration.name == "authentication_native_redirect" {
        ensure_authentication_native_redirect_schema(transaction)?;
    }
    if migration.name == "execution_root_registry_backfill" {
        backfill_execution_root_entries(transaction)?;
    }
    if migration.name == "destructive_operation_command_digest" {
        ensure_destructive_operation_command_digest_schema(transaction)?;
    }
    if migration.name == "canonical_work_ownership" {
        // Match the released baseline's column order before extending it.
        backfill_wait_condition_payload_columns(transaction)?;
        backfill_work_item_recheck_columns(transaction)?;
    }
    if migration.version == QUEUE_INJECTION_REQUESTS_VERSION {
        compatibility::validate_queue_table(transaction, false)?;
    }
    if migration.version != MIGRATION_COMPATIBILITY_VERSION
        || !compatibility::has_declaration(transaction)?
    {
        transaction.execute_batch(migration.sql)?;
    }
    if migration.name == "retire_work_item_in_flight" {
        refresh_retired_work_item_input_evidence(transaction)?;
        transaction.execute_batch(
            "DROP TABLE execution_protocol_work_items;
             ALTER TABLE execution_protocol_work_items_agent_owned
               RENAME TO execution_protocol_work_items;
             DROP VIEW temp.work_item_in_flight_migration_waits;",
        )?;
    }
    let backfill = match migration.name {
        "explicit_episode_continuity" => Some(RuntimeBackfill::EpisodeContinuity),
        "qualified_input_evidence" => Some(RuntimeBackfill::InputEvidence),
        "qualified_work_wait_continuation" => Some(RuntimeBackfill::WorkDomain),
        "canonical_work_ownership" => Some(RuntimeBackfill::CanonicalWorkOwnership),
        "canonical_scheduling_ownership" => Some(RuntimeBackfill::CanonicalSchedulingOwnership),
        "qualified_task_result_domain" => {
            transaction.execute_batch(schema::TASK_STOP_SCHEMA)?;
            Some(RuntimeBackfill::TaskDomain)
        }
        "qualified_scheduling_domain" => Some(RuntimeBackfill::Scheduling),
        "canonical_current_read_ownership" => Some(RuntimeBackfill::CanonicalCurrentReadOwnership),
        "canonical_input_evidence_ownership" => {
            Some(RuntimeBackfill::CanonicalInputEvidenceOwnership)
        }
        "canonical_task_ownership" => Some(RuntimeBackfill::CanonicalTaskOwnership),
        "repair_input_evidence_ownership" => Some(RuntimeBackfill::RepairInputEvidenceOwnership),
        ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_NAME => {
            Some(RuntimeBackfill::ActiveEpisodeAliasBuilderRepair)
        }
        "actual_dispatch_memory_responsibility" => Some(RuntimeBackfill::DispatchMemory),
        _ => None,
    };
    if let Some(backfill) = backfill {
        runtime_backfill(transaction, backfill)?;
    }
    if migration.name == RETIRE_STORAGE_DOMAINS_NAME {
        retire_storage_domains(transaction)?;
    }
    if migration.name == "execution_protocol_authority" {
        backfill_execution_protocol_authority(transaction)?;
    }
    if migration.name == "drop_work_item_readiness" {
        drop_work_item_readiness(transaction)?;
    }
    if migration.name == "retire_outcome_needs_repair" {
        migrate_retired_outcome_needs_repair(transaction)?;
    }
    if migration.name == "repair_retired_outcome_current_fingerprint" {
        repair_retired_outcome_current_fingerprint(transaction)?;
    }
    if migration.name == "repair_retired_destructive_operation_turn_fingerprints" {
        repair_retired_destructive_operation_turn_fingerprints(transaction)?;
    }
    if migration.name == "repair_turn_terminal_and_work_execution_input_evidence" {
        repair_turn_terminal_and_work_execution_input_evidence(transaction)?;
    }
    if migration.name == "strict_runtime_sequences" {
        migrate_runtime_sequences(transaction)?;
    }
    if migration.name == "runtime_retention_created_at_indexes" {
        migrate_runtime_retention_created_at_indexes(transaction)?;
    }
    if migration.name == "observer_sync_identity_foundations" {
        backfill_observer_sync_identity_foundations(transaction)?;
    }
    if migration.name == "brief_created_event_linkage" {
        backfill_brief_created_event_linkage(transaction)?;
    }
    if migration.name == "agent_display_names" {
        ensure_agent_display_names_schema(transaction)?;
    }
    if migration.name == MEMORY_REBUILD_KEYSET_INDEXES_NAME {
        migrate_memory_rebuild_keyset_indexes(transaction)?;
    }
    if migration.name == WORK_ITEM_AGENT_UPDATED_INDEX_NAME {
        migrate_work_item_agent_updated_index(transaction)?;
    }
    if migration.name == "briefs_agent_latest_index" {
        migrate_briefs_agent_latest_index(transaction)?;
    }
    if migration.name == "index_recent_transcript_window" {
        migrate_recent_transcript_window_index(transaction)?;
    }
    if migration.name == "index_startup_recovery_sources" {
        migrate_startup_recovery_indexes(transaction)?;
    }
    if migration.name == "turn_activation_attachments" {
        migrate_task_preparation_indexes(transaction)?;
    }
    if migration.name == "current_run_abort_intents"
        && table_exists_tx(transaction, "turn_records")?
    {
        // Keep corrupt history writable and visible to fail-closed runtime reads.
        transaction.execute_batch(schema::CURRENT_RUN_ABORT_HISTORY_INDEX_SCHEMA)?;
    }
    if migration.name == WORKSPACE_USAGE_ACTIVE_REFERENCE_INDEXES_NAME {
        migrate_workspace_usage_active_reference_indexes(transaction)?;
    }
    if migration.name == WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME {
        migrate_workspace_usage_agent_states_indexes(transaction)?;
    }
    if migration.name == WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME {
        migrate_workspace_state_execution_root_indexes(transaction)?;
    }
    if migration.name == RECENT_EVIDENCE_INDEXES_NAME {
        migrate_recent_evidence_indexes(transaction)?;
    }
    if migration.name == INPUT_TRUSTED_OPERATOR_INDEX_NAME
        && table_exists_internal(transaction, "messages")?
    {
        // Keep the guarded expression identical to window_query. The legacy
        // operator anchor has different authority and tie-break contracts.
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_messages_input_trusted_operator_scope
             ON messages(agent_id, identity_incarnation, message_seq DESC, created_at DESC, evidence_id DESC)
             WHERE identity_incarnation IS NOT NULL AND message_seq IS NOT NULL
               AND CASE WHEN json_valid(payload_json) THEN
                 json_extract(payload_json,'$.authority_class') IN ('operator_instruction','trusted_operator')
                 AND json_extract(payload_json,'$.origin.kind')='operator'
               ELSE 0 END;",
        )?;
    }
    if migration.name == TOOL_EXECUTIONS_CACHE_HEADER_INDEX_NAME
        && table_exists_internal(transaction, "tool_executions")?
    {
        transaction.execute_batch(crate::schema::TOOL_EXECUTIONS_CACHE_HEADER_INDEX)?;
    }
    if migration.version >= MIGRATION_COMPATIBILITY_VERSION {
        transaction.execute(
            "INSERT INTO schema_migrations (version, name, applied_at, backward_compatible)
             VALUES (?1, ?2, ?3, ?4)",
            (
                migration.version,
                migration.name,
                timestamp(Utc::now()),
                migration.backward_compatible(),
            ),
        )?;
        return Ok(());
    }
    transaction.execute(
        "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
        (
            migration.version,
            migration.name,
            Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ),
    )?;
    Ok(())
}

/// Rebind only proofs that matched the exact pre-migration WorkExecution row.
fn refresh_retired_work_item_input_evidence(transaction: &Transaction<'_>) -> Result<()> {
    use serde_json::{json, Value};

    let current_exists = table_exists_tx(transaction, "input_evidence_current")?;
    let seed_tables = [
        "input_evidence_eligibility",
        "input_evidence_seed_recovery_current",
    ]
    .into_iter()
    .map(|table| Ok((table, table_exists_tx(transaction, table)?)))
    .collect::<Result<Vec<_>>>()?;
    let seeds_exist = table_exists_tx(transaction, "episode_continuity_seeds")?;
    if !current_exists && (!seeds_exist || !seed_tables.iter().any(|(_, exists)| *exists)) {
        return Ok(());
    }

    // Mirrors RuntimeDb's WorkExecution fingerprint. Only the fixed proofs
    // include the body digest in this JSON; Current stores it separately.
    let fingerprint = |revision, generation, lifecycle: &str, payload: &str| {
        json!({
            "content_hash": null,
            "sequence": null,
            "turn_index": null,
            "created_at": "",
            "owner_kind": null,
            "owner_id": null,
            "revision_marker": format!("{revision}:{generation}:{lifecycle}"),
            "payload_bytes": payload.len(),
            "related_turn_id": null,
        })
    };
    let mut pairs = transaction.prepare(
        "SELECT old.agent_id, old.work_item_id, old.source_revision,
                old.generation, old.payload_json, new.generation, new.lifecycle_state,
                new.payload_json
         FROM execution_protocol_work_items old
         JOIN execution_protocol_work_items_agent_owned new USING (agent_id, work_item_id)
         WHERE old.lifecycle_state = 'in_flight'",
    )?;
    let mut pairs = pairs.query([])?;
    while let Some(pair) = pairs.next()? {
        let agent: String = pair.get(0)?;
        let work: String = pair.get(1)?;
        let revision: i64 = pair.get(2)?;
        let old_payload: String = pair.get(4)?;
        let new_lifecycle: String = pair.get(6)?;
        let new_payload: String = pair.get(7)?;
        let mut old = fingerprint(revision, pair.get::<_, i64>(3)?, "in_flight", &old_payload);
        let mut new = fingerprint(
            revision,
            pair.get::<_, i64>(5)?,
            new_lifecycle.as_str(),
            &new_payload,
        );
        let old_digest = bytes_sha256_hex(old_payload.as_bytes());
        let new_digest = bytes_sha256_hex(new_payload.as_bytes());
        if current_exists {
            let mut select = transaction.prepare_cached(
                "SELECT DISTINCT fingerprint_json FROM input_evidence_current
                 WHERE agent_id = ?1 AND family = 'work_execution' AND record_id = ?2
                   AND availability = 'present' AND content_digest = ?3",
            )?;
            let mut update = transaction.prepare_cached(
                "UPDATE input_evidence_current SET fingerprint_json = ?5, content_digest = ?6
                 WHERE agent_id = ?1 AND family = 'work_execution' AND record_id = ?2
                   AND availability = 'present' AND content_digest = ?3 AND fingerprint_json = ?4",
            )?;
            let proofs = select
                .query_map(params![agent, work, old_digest], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for proof in proofs {
                if serde_json::from_str::<Value>(&proof).is_ok_and(|value| value == old) {
                    update.execute(params![
                        agent,
                        work,
                        old_digest,
                        proof,
                        new.to_string(),
                        new_digest
                    ])?;
                }
            }
        }
        if seeds_exist {
            old["frozen_payload_digest"] = json!(old_digest);
            new["frozen_payload_digest"] = json!(new_digest);
            for (table, _) in seed_tables.iter().filter(|(_, exists)| *exists) {
                let scope = "family = 'work_execution' AND record_id = ?2
                             AND seed_id IN (
                                SELECT seed_id FROM episode_continuity_seeds WHERE agent_id = ?1
                             )";
                let mut select = transaction.prepare_cached(&format!(
                    "SELECT DISTINCT fingerprint_json FROM {table} WHERE {scope}"
                ))?;
                let mut update = transaction.prepare_cached(&format!(
                    "UPDATE {table} SET fingerprint_json = ?4
                     WHERE {scope} AND fingerprint_json = ?3"
                ))?;
                let proofs = select
                    .query_map(params![agent, work], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for proof in proofs {
                    if serde_json::from_str::<Value>(&proof).is_ok_and(|value| value == old) {
                        update.execute(params![agent, work, proof, new.to_string()])?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// v115: converge the retired WorkItem `needs_repair` outcome encoding.
///
/// The payload rewrite and the input-evidence fingerprint refresh share one
/// transaction: admission recomputes the payload digest and compares it with the
/// frozen evidence copy, so a payload-only rewrite would fail closed on the very
/// agents this migration is meant to unblock. Damaged legacy rows abort the
/// migration instead of being silently legalized: rows whose payload is not
/// valid JSON are checked up front, because the rewrite selection below only
/// inspects valid JSON and would otherwise mark such rows as migrated while
/// every outcome read of them keeps failing.
fn migrate_retired_outcome_needs_repair(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "execution_protocol_outcomes")? {
        return Ok(());
    }
    let damaged = transaction
        .query_row(
            "SELECT agent_id, outcome_id
             FROM execution_protocol_outcomes
             WHERE NOT json_valid(payload_json)
             LIMIT 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((damaged_agent_id, damaged_outcome_id)) = damaged {
        bail!(
            "execution_protocol_outcomes row {damaged_outcome_id} of agent \
             {damaged_agent_id} has malformed payload_json; refusing to mark \
             damaged outcome data as migrated"
        );
    }
    let legacy = {
        let mut statement = transaction.prepare(
            "SELECT agent_id, outcome_id, payload_json
             FROM execution_protocol_outcomes
             WHERE json_valid(payload_json)
               AND json_extract(payload_json, '$.outcome.outcome.kind') = 'needs_repair'
             ORDER BY agent_id, outcome_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for (agent_id, outcome_id, payload) in legacy {
        let Some(rewritten) = crate::execution::rewrite_outcome_needs_repair(&payload)? else {
            continue;
        };
        transaction.execute(
            "UPDATE execution_protocol_outcomes SET payload_json = ?1
             WHERE agent_id = ?2 AND outcome_id = ?3",
            params![rewritten, agent_id, outcome_id],
        )?;
        refresh_retired_outcome_input_evidence_tx(transaction, &agent_id, &outcome_id, &rewritten)?;
    }
    Ok(())
}

/// Refresh a rewritten outcome without changing its identity or evidence revisions.
/// Fixed seed evidence freezes the body in its fingerprint; Current keeps the
/// body digest alongside, not inside, the metadata fingerprint.
fn refresh_retired_outcome_input_evidence_tx(
    transaction: &Transaction<'_>,
    agent_id: &str,
    outcome_id: &str,
    payload: &str,
) -> Result<()> {
    let payload_bytes = i64::try_from(payload.len()).context("outcome payload exceeds i64")?;
    let digest = bytes_sha256_hex(payload.as_bytes());
    let seed_scope = if table_exists_tx(transaction, "episode_continuity_seeds")? {
        " AND seed_id IN (SELECT seed_id FROM episode_continuity_seeds WHERE agent_id = ?4)"
    } else {
        ""
    };
    for (table, sql) in [
        (
            "input_evidence_eligibility",
            format!(
                "UPDATE input_evidence_eligibility
                 SET fingerprint_json = json_set(
                   fingerprint_json,
                   '$.payload_bytes', ?1,
                   '$.frozen_payload_digest', ?2
                 )
                 WHERE family = 'outcome' AND record_id = ?3{seed_scope}"
            ),
        ),
        (
            "input_evidence_seed_recovery_current",
            format!(
                "UPDATE input_evidence_seed_recovery_current
                 SET fingerprint_json = json_set(
                   fingerprint_json,
                   '$.payload_bytes', ?1,
                   '$.frozen_payload_digest', ?2
                 )
                 WHERE family = 'outcome' AND record_id = ?3{seed_scope}"
            ),
        ),
    ] {
        if table_exists_tx(transaction, table)? {
            transaction.execute(&sql, params![payload_bytes, &digest, outcome_id, agent_id])?;
        }
    }
    if table_exists_tx(transaction, "input_evidence_current")? {
        transaction.execute(
            "UPDATE input_evidence_current
             SET content_digest = ?1,
                 fingerprint_json = json_set(fingerprint_json, '$.payload_bytes', ?2)
             WHERE agent_id = ?3 AND family = 'outcome' AND record_id = ?4",
            params![&digest, payload_bytes, agent_id, outcome_id],
        )?;
    }
    Ok(())
}

/// Old v115 wrote the rewritten digest into two independent fields. Only undo
/// the extra write when both digests and the rest of the Current fingerprint
/// match the canonical v115 rewrite; leave other evidence to normal admission.
fn repair_retired_outcome_current_fingerprint(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "input_evidence_current")?
        || !table_exists_tx(transaction, "execution_protocol_outcomes")?
    {
        return Ok(());
    }
    let mut scan = transaction.prepare(
        "SELECT c.agent_id, c.identity_incarnation, c.record_id, c.content_digest,
                c.fingerprint_json, o.attempt_id, o.payload_json
         FROM input_evidence_current c
         JOIN execution_protocol_outcomes o
           ON o.agent_id = c.agent_id AND o.outcome_id = c.record_id
         WHERE c.family = 'outcome' AND c.availability = 'present'
           AND (c.agent_id, c.identity_incarnation, c.family, c.record_id)
               > (?1, ?2, 'outcome', ?3)
           AND CASE WHEN json_valid(c.fingerprint_json)
               THEN json_type(c.fingerprint_json, '$.frozen_payload_digest') = 'text'
               ELSE 0 END
         ORDER BY c.agent_id, c.identity_incarnation, c.family, c.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_current
         SET fingerprint_json = json_remove(fingerprint_json, '$.frozen_payload_digest')
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND family = 'outcome'
           AND record_id = ?3",
    )?;
    let mut cursor = (String::new(), 0_i64, String::new());
    loop {
        // Close the scan before mutating the table. Keep only one batch of keys.
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            if let (Ok(digest), Ok(fingerprint), Ok(attempt), Ok(payload)) = (
                row.get_ref(3)?.as_str(),
                row.get_ref(4)?.as_str(),
                row.get_ref(5)?.as_str(),
                row.get_ref(6)?.as_str(),
            ) {
                if is_retired_outcome_current_miswrite(
                    &cursor.2,
                    attempt,
                    payload,
                    digest,
                    fingerprint,
                )? {
                    repairs.push(cursor.clone());
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for (agent, incarnation, outcome) in repairs {
            repair.execute(params![agent, incarnation, outcome])?;
        }
    }
}

fn is_retired_outcome_current_miswrite(
    outcome_id: &str,
    attempt_id: &str,
    payload: &str,
    content_digest: &str,
    fingerprint: &str,
) -> Result<bool> {
    use holon_domain::execution_protocol::{
        ExecutionOutcome, ExecutionOutcomeRecord, WorkItemOutcome,
    };
    use serde_json::{json, Value};

    let Ok(mut body) = serde_json::from_str::<Value>(payload) else {
        return Ok(false);
    };
    let Ok(outcome) = serde_json::from_value::<ExecutionOutcomeRecord>(body.clone()) else {
        return Ok(false);
    };
    let ExecutionOutcome::WorkItem(WorkItemOutcome::Interrupted { reason }) = outcome.outcome
    else {
        return Ok(false);
    };
    if outcome.outcome_id != outcome_id || outcome.attempt_id != attempt_id {
        return Ok(false);
    }
    // Round-trip the actual v115 mapping, not just the "interrupted" tag.
    body["outcome"] = json!({
        "owner": "work_item",
        "outcome": {"kind": "needs_repair", "repair_id": reason},
    });
    if crate::execution::rewrite_outcome_needs_repair(&serde_json::to_string(&body)?)?.as_deref()
        != Some(payload)
    {
        return Ok(false);
    }
    // Mirrors RuntimeDb's Outcome fingerprint_on projection, plus the field
    // incorrectly added by old v115.
    let expected = json!({
        "content_hash": null,
        "sequence": null,
        "turn_index": null,
        "created_at": outcome.created_at,
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": attempt_id,
        "payload_bytes": payload.len(),
        "related_turn_id": null,
        "frozen_payload_digest": content_digest,
    });
    Ok(
        serde_json::from_str::<Value>(fingerprint).is_ok_and(|value| value == expected)
            && bytes_sha256_hex(payload.as_bytes()) == content_digest,
    )
}

fn bytes_sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn migrate_task_preparation_indexes(transaction: &Transaction<'_>) -> Result<()> {
    // Sparse historical schemas may omit a canonical source; never invent it.
    if table_exists_tx(transaction, "turn_records")? {
        transaction.execute_batch(schema::TURN_ACTIVATION_ATTACHMENTS_SCHEMA)?;
    }
    for (table, sql) in [
        (
            "wait_conditions",
            // An exact waiter successor is a rowid range within this owner.
            "CREATE INDEX IF NOT EXISTS idx_wait_conditions_agent_owner
             ON wait_conditions(agent_id, work_item_id);",
        ),
        (
            "task_domain_records",
            // Absence checks name one Task key, including foreign scopes.
            "CREATE INDEX IF NOT EXISTS idx_task_domain_records_known_key
             ON task_domain_records(family, record_id) WHERE availability != 'absent';",
        ),
        (
            "task_stop_effects",
            schema::TASK_STOP_PENDING_FRONTIER_SCHEMA,
        ),
    ] {
        if table_exists_tx(transaction, table)? {
            transaction.execute_batch(sql)?;
        }
    }
    Ok(())
}

fn migrate_startup_recovery_indexes(transaction: &Transaction<'_>) -> Result<()> {
    // Sparse historical schemas can legitimately omit either source table.
    if table_exists_tx(transaction, "turn_records")? {
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_turn_records_startup_terminal_source
             ON turn_records(agent_id, trigger_message_id, completed_at)
             WHERE trigger_message_id IS NOT NULL AND terminal_kind IS NOT NULL
               AND terminal_kind <> 'interrupted';",
        )?;
    }
    if table_exists_tx(transaction, "execution_protocol_attempts")? {
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_execution_protocol_interrupted_agents
             ON execution_protocol_attempts(agent_id)
             WHERE lifecycle_state = 'interrupted';",
        )?;
    }
    Ok(())
}

/// Partial indexes for active-only workspace reference checks (#5906).
///
/// `check_worktree_real_references_on` runs in both reader preflights and
/// `BEGIN IMMEDIATE` worktree handoff/removal transactions. Indexing only the
/// active non-terminal subset decouples lookup and write-lock duration from
/// total historical row counts while keeping corrupt `tool_executions` rows
/// writable and visible to fail-closed `MalformedEvidence` checks.
fn migrate_workspace_usage_active_reference_indexes(transaction: &Transaction<'_>) -> Result<()> {
    if table_exists_tx(transaction, "tool_executions")? {
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_tool_executions_pending_candidates
             ON tool_executions(evidence_id)
             WHERE CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json, '$.status') = 'pending'
                   ELSE 1 END;",
        )?;
    }
    if table_exists_tx(transaction, "tasks")? {
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_tasks_nonterminal
             ON tasks(task_id)
             WHERE status NOT IN ('completed', 'failed', 'cancelled', 'interrupted');",
        )?;
    }
    if table_exists_tx(transaction, "turn_records")? {
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_turn_records_nonterminal
             ON turn_records(turn_id)
             WHERE terminal_kind IS NULL;",
        )?;
    }
    Ok(())
}

/// Additive partial index for active or malformed `agent_states` rows (#5956).
///
/// Excludes retired/deleted/stopped `agent_states` rows that have valid JSON
/// object payloads, `NULL` `active_workspace_id` / `current_run_id` columns,
/// and no active workspace selection, legacy worktree session, or active
/// `current_run_id` in `payload_json`, while keeping column-bound, corrupt, or
/// non-object rows writable and visible to fail-closed `MalformedEvidence`
/// checks.
fn migrate_workspace_usage_agent_states_indexes(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "agent_states")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(agent_states)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let has_required_columns = ["active_workspace_id", "current_run_id", "payload_json"]
        .iter()
        .all(|expected| columns.iter().any(|col| col == expected));
    if !has_required_columns {
        return Ok(());
    }
    transaction.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_agent_states_workspace_usage_candidates
         ON agent_states(agent_id)
         WHERE active_workspace_id IS NOT NULL
            OR current_run_id IS NOT NULL
            OR CASE
                 WHEN json_valid(payload_json) THEN
                   json_type(payload_json) != 'object'
                   OR json_extract(payload_json, '$.active_workspace_entry') IS NOT NULL
                   OR json_extract(payload_json, '$.worktree_session') IS NOT NULL
                   OR json_extract(payload_json, '$.current_run_id') IS NOT NULL
                 ELSE 1
               END;",
    )?;
    Ok(())
}

/// Additive partial/expression indexes for scoped `workspace_state` execution-root
/// visibility and malformed-JSON fail-closed detection (#5981).
fn migrate_workspace_state_execution_root_indexes(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "execution_root_entries")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(execution_root_entries)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let has_required_columns = [
        "execution_root_id",
        "workspace_id",
        "removed_at",
        "payload_json",
    ]
    .iter()
    .all(|expected| columns.iter().any(|col| col == expected));
    if !has_required_columns {
        return Ok(());
    }
    transaction.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_execution_root_entries_workspace_active
         ON execution_root_entries(workspace_id)
         WHERE removed_at IS NULL;

         CREATE INDEX IF NOT EXISTS idx_execution_root_entries_registrar
         ON execution_root_entries(
           (CASE WHEN json_valid(payload_json)
                 THEN json_extract(payload_json, '$.worktree.registered_by_agent_id')
                 ELSE NULL END),
           removed_at
         )
         WHERE CASE
                 WHEN json_valid(payload_json) THEN
                   json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                 ELSE 0
               END;

         CREATE INDEX IF NOT EXISTS idx_execution_root_entries_malformed
         ON execution_root_entries(execution_root_id)
         WHERE CASE
                 WHEN json_valid(payload_json) THEN
                   json_type(payload_json) != 'object'
                   OR (
                     json_extract(payload_json, '$.worktree') IS NOT NULL
                     AND json_type(payload_json, '$.worktree') != 'object'
                   )
                   OR (
                     json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                     AND json_type(payload_json, '$.worktree.registered_by_agent_id') != 'text'
                   )
                 ELSE 1
               END;",
    )?;
    Ok(())
}

fn ensure_turn_replay_source_index_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "turn_records")? {
        return Ok(());
    }

    let columns = transaction
        .prepare("PRAGMA table_info(turn_records)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns
        .iter()
        .any(|column| column == "replay_source_turn_id")
    {
        transaction
            .execute_batch("ALTER TABLE turn_records ADD COLUMN replay_source_turn_id TEXT")?;
    }
    transaction.execute_batch(
        r#"
UPDATE turn_records
SET replay_source_turn_id = json_extract(payload_json, '$.replay.source_turn_id')
WHERE replay_source_turn_id IS NULL
  AND json_valid(payload_json)
  AND json_type(payload_json, '$.replay.source_turn_id') = 'text';

CREATE INDEX IF NOT EXISTS idx_turn_records_replay_source
  ON turn_records(agent_id, replay_source_turn_id)
  WHERE replay_source_turn_id IS NOT NULL;
"#,
    )?;
    Ok(())
}

fn backfill_execution_root_entries(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "execution_root_entries")?
        || !table_exists_tx(transaction, "agent_states")?
    {
        return Ok(());
    }
    let mut statement = transaction.prepare(
        "SELECT payload_json FROM agent_states
         WHERE payload_json IS NOT NULL
         ORDER BY agent_id ASC",
    )?;
    let payloads = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    for payload in payloads {
        let state: AgentState = match serde_json::from_str(&payload) {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(%error, "skipping invalid agent state during execution root backfill");
                continue;
            }
        };
        let Some(active) = state.active_workspace_entry else {
            continue;
        };
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT created_at, payload_json
                 FROM execution_root_entries
                 WHERE execution_root_id = ?1",
                [&active.execution_root_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let created_at = existing
            .as_ref()
            .map(|(created_at, _)| created_at.clone())
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        let worktree = existing
            .and_then(|(_, payload)| serde_json::from_str::<ExecutionRootEntry>(&payload).ok())
            .and_then(|entry| entry.worktree);
        let entry = ExecutionRootEntry {
            execution_root_id: active.execution_root_id,
            workspace_id: active.workspace_id,
            filesystem_path: active.execution_root,
            root_kind: active.projection_kind,
            worktree,
            created_at,
            removed_at: None,
        };
        // v56 reconstructs existing evidence before the v142 admission
        // tables exist. It does not grant a new user access to a root.
        upsert_execution_root_entry_unchecked_tx(transaction, &entry)?;
    }
    Ok(())
}

/// Backfills the durable Agent identity reservation registry and seeds the
/// observer-sync capability verification table.
///
/// The registry (`agent_identities`) is authoritative for current
/// availability: an Active row keeps the id reserved and available, any other
/// status is a tombstone. Historical sources (`agent_states`, deletion jobs,
/// audit scopes, the legacy `agents` table) only add reservations the
/// registry lacks, always as retired tombstones, so a historical id can never
/// be silently reused after migration.
///
/// Reservations are deliberately not epoch-scoped: the existing deletion
/// contract already promises ids stay reserved forever, so an epoch rotation
/// never releases them.
fn table_exists_tx(transaction: &Transaction<'_>, table: &str) -> Result<bool> {
    let count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |row| row.get(0),
    )?;
    Ok(count == 1)
}

fn ensure_agent_display_names_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "agent_identities")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(agent_identities)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (column, definition) in [("name", "name TEXT"), ("name_key", "name_key TEXT")] {
        if !columns.iter().any(|existing| existing == column) {
            transaction.execute_batch(&format!(
                "ALTER TABLE agent_identities ADD COLUMN {definition};"
            ))?;
        }
    }
    transaction.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_agent_identities_name_unique
           ON agent_identities(name_key)
           WHERE name_key IS NOT NULL;",
    )?;
    Ok(())
}

fn ensure_destructive_operation_command_digest_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "destructive_operations")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(destructive_operations)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == "command_digest") {
        transaction.execute_batch(
            "ALTER TABLE destructive_operations \
             ADD COLUMN command_digest TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

/// Adds the immutable `created_event_seq` linkage column and its uniqueness
/// index. Name-accepted upgrade paths can reach this migration without the
/// historical evidence tables, so the column work is gated on `briefs`
/// existing and is idempotent under downgrade/re-upgrade cycles that keep
/// the column while losing the migration record.
fn ensure_brief_created_event_linkage_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "briefs")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(briefs)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == "created_event_seq") {
        transaction.execute_batch("ALTER TABLE briefs ADD COLUMN created_event_seq INTEGER;")?;
    }
    transaction.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS briefs_agent_created_event_seq
           ON briefs(agent_id, created_event_seq)
           WHERE created_event_seq IS NOT NULL;",
    )?;
    Ok(())
}

fn ensure_turn_owner_identity_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "turn_records")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(turn_records)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (column, definition) in [
        ("owner_kind", "owner_kind TEXT"),
        ("owner_id", "owner_id TEXT"),
    ] {
        if !columns.iter().any(|existing| existing == column) {
            transaction.execute_batch(&format!(
                "ALTER TABLE turn_records ADD COLUMN {definition};"
            ))?;
        }
    }
    transaction.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_turn_records_owner
           ON turn_records(agent_id, owner_kind, owner_id, turn_index, created_at);",
    )?;
    Ok(())
}

fn ensure_turn_content_deletion_schema(transaction: &Transaction<'_>) -> Result<()> {
    // `content_deleted_at` is the authoritative read boundary for deleted
    // turn content: NULL keeps ordinary history queries untouched, and a
    // non-null timestamp marks the first successful deletion. The pending
    // queue fences turn-exclusive artifact paths from commit time until
    // the async unlink succeeds; see docs/rfcs/conversation-turn-deletion.md.
    if table_exists_tx(transaction, "turn_records")? {
        let columns = transaction
            .prepare("PRAGMA table_info(turn_records)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if !columns
            .iter()
            .any(|existing| existing == "content_deleted_at")
        {
            transaction
                .execute_batch("ALTER TABLE turn_records ADD COLUMN content_deleted_at TEXT;")?;
        }
    }
    transaction.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS pending_artifact_deletions (
  agent_id TEXT NOT NULL,
  relative_path TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, relative_path)
);
"#,
    )?;
    Ok(())
}

fn retire_destructive_operation_fences(transaction: &Transaction<'_>) -> Result<()> {
    if table_exists_tx(transaction, "turn_records")? {
        // Old dispatch ownership is not proof of the outcome. Carry the no-replay
        // barrier forward for unfinished turns without changing terminals or receipts.
        transaction.execute_batch(
            r#"
UPDATE turn_records
SET payload_json = CASE
  WHEN terminal_kind IS NULL THEN json_remove(
    json_set(payload_json, '$.external_side_effect_possible', json('true')),
    '$.destructive_operation_id')
  ELSE json_remove(payload_json, '$.destructive_operation_id')
END
WHERE json_extract(payload_json, '$.destructive_operation_id') IS NOT NULL;
"#,
        )?;
    }
    if table_exists_tx(transaction, "runtime_metadata")? {
        transaction.execute(
            "DELETE FROM runtime_metadata WHERE key GLOB 'destructive_operation_closed:*'",
            [],
        )?;
    }
    Ok(())
}

/// v123: re-freeze Turn input-evidence fingerprints drifted by the v121
/// `retire_destructive_operation_fences` rewrite.
///
/// v121 removed `$.destructive_operation_id` from `turn_records.payload_json`
/// (and added `$.external_side_effect_possible` to unfinished turns) without
/// refreshing the frozen Turn fingerprints, so read-time qualification fails
/// with `ProjectionChanged` and quarantines agents at runtime construction.
/// Only drift attributable to that rewrite is repaired: the current payload no
/// longer carries the fence key and every non-body fingerprint field still
/// matches the row. Other drifted rows are counted, logged, and left
/// unchanged instead of being silently legalized.
fn repair_retired_destructive_operation_turn_fingerprints(
    transaction: &Transaction<'_>,
) -> Result<()> {
    if !table_exists_tx(transaction, "turn_records")? {
        return Ok(());
    }
    let mut counters = TurnFingerprintRepairCounters::default();
    if table_exists_tx(transaction, "input_evidence_current")? {
        repair_turn_fingerprints_current(transaction, &mut counters)?;
    }
    if table_exists_tx(transaction, "input_evidence_eligibility")? {
        repair_turn_fingerprints_eligibility(transaction, &mut counters)?;
    }
    if table_exists_tx(transaction, "input_evidence_seed_recovery_current")? {
        repair_turn_fingerprints_seed_recovery(transaction, &mut counters)?;
    }
    counters.report(transaction)?;
    Ok(())
}

#[derive(Default)]
struct TurnFingerprintRepairCounters {
    repaired_current: u64,
    repaired_eligibility: u64,
    repaired_seed_recovery: u64,
    non_v121_current: u64,
    non_v121_eligibility: u64,
    non_v121_seed_recovery: u64,
}

impl TurnFingerprintRepairCounters {
    fn report(&self, transaction: &Transaction<'_>) -> Result<()> {
        let drifted =
            self.non_v121_current + self.non_v121_eligibility + self.non_v121_seed_recovery;
        if drifted > 0 {
            tracing::warn!(
                non_v121_current = self.non_v121_current,
                non_v121_eligibility = self.non_v121_eligibility,
                non_v121_seed_recovery = self.non_v121_seed_recovery,
                "Turn input-evidence drift is not attributable to the retired destructive-operation fence rewrite; rows were left unchanged for diagnosis"
            );
        }
        tracing::info!(
            repaired_current = self.repaired_current,
            repaired_eligibility = self.repaired_eligibility,
            repaired_seed_recovery = self.repaired_seed_recovery,
            non_v121_total = drifted,
            "re-froze Turn input-evidence fingerprints drifted by the fence retirement"
        );
        if !table_exists_tx(transaction, "runtime_metadata")? {
            return Ok(());
        }
        let report = serde_json::json!({
            "repaired": {
                "input_evidence_current": self.repaired_current,
                "input_evidence_eligibility": self.repaired_eligibility,
                "input_evidence_seed_recovery_current": self.repaired_seed_recovery,
            },
            "non_v121": {
                "input_evidence_current": self.non_v121_current,
                "input_evidence_eligibility": self.non_v121_eligibility,
                "input_evidence_seed_recovery_current": self.non_v121_seed_recovery,
            },
        })
        .to_string();
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        transaction.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES ('repair_retired_destructive_operation_turn_fingerprints', ?1, ?2, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![report, now],
        )?;
        Ok(())
    }
}

enum TurnFingerprintDrift {
    Repair {
        payload_bytes: i64,
        payload_digest: String,
    },
    NotAttributable,
}

/// Mirrors RuntimeDb's Turn `fingerprint_on` projection
/// (`runtime_db::input_evidence_snapshot`): every Turn fingerprint field
/// except the body-dependent `payload_bytes` and `frozen_payload_digest`.
fn turn_fingerprint_metadata_matches(
    stored: &serde_json::Value,
    turn_index: i64,
    created_at: &str,
    owner_kind: Option<&str>,
    owner_id: Option<&str>,
) -> bool {
    let optional_text = |stored: &serde_json::Value, name: &str, expected: Option<&str>| match (
        stored.get(name),
        expected,
    ) {
        (None, _) => false,
        (Some(field), None) => field.is_null(),
        (Some(field), Some(text)) => field.as_str() == Some(text),
    };
    stored
        .get("content_hash")
        .is_some_and(serde_json::Value::is_null)
        && stored
            .get("sequence")
            .is_some_and(serde_json::Value::is_null)
        && stored.get("turn_index").and_then(serde_json::Value::as_i64) == Some(turn_index)
        && stored.get("created_at").and_then(serde_json::Value::as_str) == Some(created_at)
        && optional_text(stored, "owner_kind", owner_kind)
        && optional_text(stored, "owner_id", owner_id)
        && stored
            .get("revision_marker")
            .and_then(serde_json::Value::as_str)
            == Some("canonical_body")
        && stored
            .get("related_turn_id")
            .is_some_and(serde_json::Value::is_null)
}

/// Classify one drifted Turn fingerprint row against the v121 rewrite shape.
fn classify_turn_fingerprint_drift(
    fingerprint_json: &str,
    turn_index: i64,
    created_at: &str,
    owner_kind: Option<&str>,
    owner_id: Option<&str>,
    payload: &str,
    payload_is_json: bool,
    fence_key: Option<rusqlite::types::Value>,
) -> Result<TurnFingerprintDrift> {
    if !payload_is_json || fence_key.is_some() {
        return Ok(TurnFingerprintDrift::NotAttributable);
    }
    let Ok(stored) = serde_json::from_str::<serde_json::Value>(fingerprint_json) else {
        return Ok(TurnFingerprintDrift::NotAttributable);
    };
    if !turn_fingerprint_metadata_matches(&stored, turn_index, created_at, owner_kind, owner_id) {
        return Ok(TurnFingerprintDrift::NotAttributable);
    }
    Ok(TurnFingerprintDrift::Repair {
        payload_bytes: i64::try_from(payload.len()).context("turn payload exceeds i64")?,
        payload_digest: bytes_sha256_hex(payload.as_bytes()),
    })
}

fn turn_row_drift(
    row: &rusqlite::Row<'_>,
    fingerprint_col: usize,
    turn_index_col: usize,
    created_at_col: usize,
    owner_kind_col: usize,
    owner_id_col: usize,
    payload_col: usize,
    payload_valid_col: usize,
    fence_col: usize,
) -> Result<TurnFingerprintDrift> {
    let fingerprint_json = row
        .get_ref(fingerprint_col)
        .ok()
        .and_then(|value| value.as_str().ok());
    let payload = row
        .get_ref(payload_col)
        .ok()
        .and_then(|value| value.as_str().ok());
    match (fingerprint_json, payload) {
        (Some(fingerprint_json), Some(payload)) => classify_turn_fingerprint_drift(
            fingerprint_json,
            row.get::<_, i64>(turn_index_col)?,
            &row.get::<_, String>(created_at_col)?,
            row.get::<_, Option<String>>(owner_kind_col)?.as_deref(),
            row.get::<_, Option<String>>(owner_id_col)?.as_deref(),
            payload,
            row.get::<_, i64>(payload_valid_col)? != 0,
            row.get::<_, Option<rusqlite::types::Value>>(fence_col)?,
        ),
        _ => Ok(TurnFingerprintDrift::NotAttributable),
    }
}

fn repair_turn_fingerprints_current(
    transaction: &Transaction<'_>,
    counters: &mut TurnFingerprintRepairCounters,
) -> Result<()> {
    // Current aliases keep the body digest in its own column and demand full
    // fingerprint equality, so the repair drops any stray frozen digest.
    let mut scan = transaction.prepare(
        "SELECT c.agent_id, c.identity_incarnation, c.record_id, c.fingerprint_json,
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                json_valid(r.payload_json),
                CASE WHEN json_valid(r.payload_json)
                     THEN json_extract(r.payload_json, '$.destructive_operation_id') END
         FROM input_evidence_current c
         JOIN turn_records r
           ON r.agent_id = c.agent_id AND r.turn_id = c.record_id
         WHERE c.family = 'turn' AND c.availability = 'present'
           AND (c.agent_id, c.identity_incarnation, c.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(c.fingerprint_json)
               THEN COALESCE(json_extract(c.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY c.agent_id, c.identity_incarnation, c.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_current
         SET content_digest = ?1,
             fingerprint_json = json_remove(
               json_set(fingerprint_json, '$.payload_bytes', ?2),
               '$.frozen_payload_digest')
         WHERE agent_id = ?3 AND identity_incarnation = ?4
           AND family = 'turn' AND record_id = ?5",
    )?;
    struct CurrentRepair {
        agent_id: String,
        identity_incarnation: i64,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), 0_i64, String::new());
    loop {
        // Close the scan before mutating the table; keep one batch of keys.
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            match turn_row_drift(row, 3, 4, 5, 6, 7, 8, 9, 10)? {
                TurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(CurrentRepair {
                    agent_id: cursor.0.clone(),
                    identity_incarnation: cursor.1,
                    record_id: cursor.2.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TurnFingerprintDrift::NotAttributable => {
                    counters.non_v121_current += 1;
                    tracing::warn!(
                        agent_id = %cursor.0,
                        turn_id = %cursor.2,
                        "input_evidence_current Turn fingerprint drift is not attributable to the retired destructive-operation fence rewrite; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_digest,
                pending.payload_bytes,
                pending.agent_id,
                pending.identity_incarnation,
                pending.record_id
            ])?;
            counters.repaired_current += 1;
        }
    }
}

fn repair_turn_fingerprints_eligibility(
    transaction: &Transaction<'_>,
    counters: &mut TurnFingerprintRepairCounters,
) -> Result<()> {
    // Fixed seed evidence freezes the body digest inside the fingerprint.
    let mut scan = transaction.prepare(
        "SELECT e.seed_id, e.capture_phase, e.record_id, e.fingerprint_json,
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                json_valid(r.payload_json),
                CASE WHEN json_valid(r.payload_json)
                     THEN json_extract(r.payload_json, '$.destructive_operation_id') END
         FROM input_evidence_eligibility e
         JOIN episode_continuity_seeds s ON s.seed_id = e.seed_id
         JOIN turn_records r
           ON r.agent_id = s.agent_id AND r.turn_id = e.record_id
         WHERE e.family = 'turn'
           AND (e.seed_id, e.capture_phase, e.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(e.fingerprint_json)
               THEN COALESCE(json_extract(e.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY e.seed_id, e.capture_phase, e.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_eligibility
         SET fingerprint_json = json_set(
               fingerprint_json,
               '$.payload_bytes', ?1,
               '$.frozen_payload_digest', ?2)
         WHERE seed_id = ?3 AND capture_phase = ?4
           AND family = 'turn' AND record_id = ?5",
    )?;
    struct EligibilityRepair {
        seed_id: String,
        capture_phase: String,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            match turn_row_drift(row, 3, 4, 5, 6, 7, 8, 9, 10)? {
                TurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(EligibilityRepair {
                    seed_id: cursor.0.clone(),
                    capture_phase: cursor.1.clone(),
                    record_id: cursor.2.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TurnFingerprintDrift::NotAttributable => {
                    counters.non_v121_eligibility += 1;
                    tracing::warn!(
                        seed_id = %cursor.0,
                        turn_id = %cursor.2,
                        "input_evidence_eligibility Turn fingerprint drift is not attributable to the retired destructive-operation fence rewrite; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_bytes,
                pending.payload_digest,
                pending.seed_id,
                pending.capture_phase,
                pending.record_id
            ])?;
            counters.repaired_eligibility += 1;
        }
    }
}

fn repair_turn_fingerprints_seed_recovery(
    transaction: &Transaction<'_>,
    counters: &mut TurnFingerprintRepairCounters,
) -> Result<()> {
    // Recovery-minted fixed evidence stores the same frozen digest shape.
    let mut scan = transaction.prepare(
        "SELECT n.seed_id, n.record_id, n.fingerprint_json,
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                json_valid(r.payload_json),
                CASE WHEN json_valid(r.payload_json)
                     THEN json_extract(r.payload_json, '$.destructive_operation_id') END
         FROM input_evidence_seed_recovery_current n
         JOIN episode_continuity_seeds s ON s.seed_id = n.seed_id
         JOIN turn_records r
           ON r.agent_id = s.agent_id AND r.turn_id = n.record_id
         WHERE n.family = 'turn'
           AND (n.seed_id, n.record_id) > (?1, ?2)
           AND CASE WHEN json_valid(n.fingerprint_json)
               THEN COALESCE(json_extract(n.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY n.seed_id, n.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_seed_recovery_current
         SET fingerprint_json = json_set(
               fingerprint_json,
               '$.payload_bytes', ?1,
               '$.frozen_payload_digest', ?2)
         WHERE seed_id = ?3 AND family = 'turn' AND record_id = ?4",
    )?;
    struct SeedRecoveryRepair {
        seed_id: String,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?);
            advanced = true;
            match turn_row_drift(row, 2, 3, 4, 5, 6, 7, 8, 9)? {
                TurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(SeedRecoveryRepair {
                    seed_id: cursor.0.clone(),
                    record_id: cursor.1.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TurnFingerprintDrift::NotAttributable => {
                    counters.non_v121_seed_recovery += 1;
                    tracing::warn!(
                        seed_id = %cursor.0,
                        turn_id = %cursor.1,
                        "input_evidence_seed_recovery_current Turn fingerprint drift is not attributable to the retired destructive-operation fence rewrite; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_bytes,
                pending.payload_digest,
                pending.seed_id,
                pending.record_id
            ])?;
            counters.repaired_seed_recovery += 1;
        }
    }
}

/// v124: re-freeze input-evidence fingerprints drifted by (a) Turn
/// terminalization writes (#4675) and (b) the work-item source-revision
/// repair tool's historical payload rewrites (#4699, before the tool learned
/// to refreeze within its own transaction).
///
/// The two repair predicates are family-separated and explicitly
/// enumerated. Turn rows repair only when the stored body carries
/// `$.terminal` and stripping that key reproduces the frozen digest
/// byte-for-byte with every non-body fingerprint field still matching the
/// row. WorkExecution rows repair only when a durable
/// `work_item_source_revision_reconciled` audit record lets the migration
/// rebuild the exact pre-repair payload — the same single-field rewrite the
/// tool applied — and the stored fingerprint matches that reconstruction.
/// Drift matching neither predicate is counted and left unchanged instead
/// of being silently legalized, mirroring v123's fail-closed posture.
fn repair_turn_terminal_and_work_execution_input_evidence(
    transaction: &Transaction<'_>,
) -> Result<()> {
    let mut counters = TerminalAndRepairToolFingerprintRepairCounters::default();
    if table_exists_tx(transaction, "turn_records")? {
        if table_exists_tx(transaction, "input_evidence_current")? {
            repair_terminal_turn_fingerprints_current(transaction, &mut counters)?;
        }
        if table_exists_tx(transaction, "input_evidence_eligibility")? {
            repair_terminal_turn_fingerprints_eligibility(transaction, &mut counters)?;
        }
        if table_exists_tx(transaction, "input_evidence_seed_recovery_current")? {
            repair_terminal_turn_fingerprints_seed_recovery(transaction, &mut counters)?;
        }
    }
    if table_exists_tx(transaction, "execution_protocol_work_items")? {
        if table_exists_tx(transaction, "input_evidence_current")? {
            repair_repair_tool_work_execution_fingerprints_current(transaction, &mut counters)?;
        }
        if table_exists_tx(transaction, "input_evidence_eligibility")? {
            repair_repair_tool_work_execution_fingerprints_eligibility(transaction, &mut counters)?;
        }
        if table_exists_tx(transaction, "input_evidence_seed_recovery_current")? {
            repair_repair_tool_work_execution_fingerprints_seed_recovery(
                transaction,
                &mut counters,
            )?;
        }
    }
    counters.report(transaction)?;
    Ok(())
}

#[derive(Default)]
struct TerminalAndRepairToolFingerprintRepairCounters {
    repaired_terminal_turn_current: u64,
    repaired_terminal_turn_eligibility: u64,
    repaired_terminal_turn_seed_recovery: u64,
    repaired_repair_tool_work_execution_current: u64,
    repaired_repair_tool_work_execution_eligibility: u64,
    repaired_repair_tool_work_execution_seed_recovery: u64,
    non_v124_current: u64,
    non_v124_eligibility: u64,
    non_v124_seed_recovery: u64,
}

impl TerminalAndRepairToolFingerprintRepairCounters {
    fn report(&self, transaction: &Transaction<'_>) -> Result<()> {
        let drifted =
            self.non_v124_current + self.non_v124_eligibility + self.non_v124_seed_recovery;
        if drifted > 0 {
            tracing::warn!(
                non_v124_current = self.non_v124_current,
                non_v124_eligibility = self.non_v124_eligibility,
                non_v124_seed_recovery = self.non_v124_seed_recovery,
                "input-evidence drift matches neither the v124 terminal nor the repair-tool predicate; rows were left unchanged for diagnosis"
            );
        }
        tracing::info!(
            repaired_terminal_turn_current = self.repaired_terminal_turn_current,
            repaired_terminal_turn_eligibility = self.repaired_terminal_turn_eligibility,
            repaired_terminal_turn_seed_recovery = self.repaired_terminal_turn_seed_recovery,
            repaired_repair_tool_work_execution_current =
                self.repaired_repair_tool_work_execution_current,
            repaired_repair_tool_work_execution_eligibility =
                self.repaired_repair_tool_work_execution_eligibility,
            repaired_repair_tool_work_execution_seed_recovery =
                self.repaired_repair_tool_work_execution_seed_recovery,
            non_v124_total = drifted,
            "re-froze Turn terminalization and repair-tool input-evidence fingerprints"
        );
        if !table_exists_tx(transaction, "runtime_metadata")? {
            return Ok(());
        }
        let report = serde_json::json!({
            "repaired_terminal_turn": {
                "input_evidence_current": self.repaired_terminal_turn_current,
                "input_evidence_eligibility": self.repaired_terminal_turn_eligibility,
                "input_evidence_seed_recovery_current": self.repaired_terminal_turn_seed_recovery,
            },
            "repaired_repair_tool_work_execution": {
                "input_evidence_current": self.repaired_repair_tool_work_execution_current,
                "input_evidence_eligibility": self.repaired_repair_tool_work_execution_eligibility,
                "input_evidence_seed_recovery_current":
                    self.repaired_repair_tool_work_execution_seed_recovery,
            },
            "non_v124": {
                "input_evidence_current": self.non_v124_current,
                "input_evidence_eligibility": self.non_v124_eligibility,
                "input_evidence_seed_recovery_current": self.non_v124_seed_recovery,
            },
        })
        .to_string();
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        transaction.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES ('repair_turn_terminal_and_work_execution_input_evidence', ?1, ?2, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![report, now],
        )?;
        Ok(())
    }
}

enum TerminalTurnFingerprintDrift {
    Repair {
        payload_bytes: i64,
        payload_digest: String,
    },
    NotAttributable,
}

/// Classify one drifted Turn fingerprint row against the terminalization
/// shape: the stored body must carry `$.terminal`, stripping that key must
/// reproduce the frozen digest byte-for-byte, and every non-body
/// fingerprint field must still match the row.
fn classify_terminal_turn_fingerprint_drift(
    fingerprint_json: &str,
    frozen_digest: Option<&str>,
    turn_index: i64,
    created_at: &str,
    owner_kind: Option<&str>,
    owner_id: Option<&str>,
    payload: &str,
    stripped: Option<&str>,
) -> Result<TerminalTurnFingerprintDrift> {
    let (Some(stripped), Some(frozen_digest)) = (stripped, frozen_digest) else {
        return Ok(TerminalTurnFingerprintDrift::NotAttributable);
    };
    if bytes_sha256_hex(stripped.as_bytes()) != frozen_digest {
        return Ok(TerminalTurnFingerprintDrift::NotAttributable);
    }
    let Ok(stored) = serde_json::from_str::<serde_json::Value>(fingerprint_json) else {
        return Ok(TerminalTurnFingerprintDrift::NotAttributable);
    };
    if !turn_fingerprint_metadata_matches(&stored, turn_index, created_at, owner_kind, owner_id) {
        return Ok(TerminalTurnFingerprintDrift::NotAttributable);
    }
    Ok(TerminalTurnFingerprintDrift::Repair {
        payload_bytes: i64::try_from(payload.len()).context("turn payload exceeds i64")?,
        payload_digest: bytes_sha256_hex(payload.as_bytes()),
    })
}

fn repair_terminal_turn_fingerprints_current(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    let mut scan = transaction.prepare(
        "SELECT c.agent_id, c.identity_incarnation, c.record_id, c.fingerprint_json,
                c.content_digest,
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                CASE WHEN json_valid(r.payload_json)
                          AND json_extract(r.payload_json, '$.terminal') IS NOT NULL
                     THEN json_remove(r.payload_json, '$.terminal') END
         FROM input_evidence_current c
         JOIN turn_records r
           ON r.agent_id = c.agent_id AND r.turn_id = c.record_id
         WHERE c.family = 'turn' AND c.availability = 'present'
           AND (c.agent_id, c.identity_incarnation, c.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(c.fingerprint_json)
               THEN COALESCE(json_extract(c.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY c.agent_id, c.identity_incarnation, c.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_current
         SET content_digest = ?1,
             fingerprint_json = json_remove(
               json_set(fingerprint_json, '$.payload_bytes', ?2),
               '$.frozen_payload_digest')
         WHERE agent_id = ?3 AND identity_incarnation = ?4
           AND family = 'turn' AND record_id = ?5",
    )?;
    struct CurrentRepair {
        agent_id: String,
        identity_incarnation: i64,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), 0_i64, String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            let drift = classify_terminal_turn_fingerprint_drift(
                &row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?.as_deref(),
                row.get(5)?,
                &row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?.as_deref(),
                row.get::<_, Option<String>>(8)?.as_deref(),
                &row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?.as_deref(),
            )?;
            match drift {
                TerminalTurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(CurrentRepair {
                    agent_id: cursor.0.clone(),
                    identity_incarnation: cursor.1,
                    record_id: cursor.2.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TerminalTurnFingerprintDrift::NotAttributable => {
                    counters.non_v124_current += 1;
                    tracing::warn!(
                        agent_id = %cursor.0,
                        turn_id = %cursor.2,
                        "input_evidence_current Turn fingerprint drift is not attributable to terminalization; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_digest,
                pending.payload_bytes,
                pending.agent_id,
                pending.identity_incarnation,
                pending.record_id
            ])?;
            counters.repaired_terminal_turn_current += 1;
        }
    }
}

fn repair_terminal_turn_fingerprints_eligibility(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    let mut scan = transaction.prepare(
        "SELECT e.seed_id, e.capture_phase, e.record_id, e.fingerprint_json,
                json_extract(e.fingerprint_json, '$.frozen_payload_digest'),
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                CASE WHEN json_valid(r.payload_json)
                          AND json_extract(r.payload_json, '$.terminal') IS NOT NULL
                     THEN json_remove(r.payload_json, '$.terminal') END
         FROM input_evidence_eligibility e
         JOIN episode_continuity_seeds s ON s.seed_id = e.seed_id
         JOIN turn_records r
           ON r.agent_id = s.agent_id AND r.turn_id = e.record_id
         WHERE e.family = 'turn'
           AND (e.seed_id, e.capture_phase, e.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(e.fingerprint_json)
               THEN COALESCE(json_extract(e.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY e.seed_id, e.capture_phase, e.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_eligibility
         SET fingerprint_json = json_set(
               fingerprint_json,
               '$.payload_bytes', ?1,
               '$.frozen_payload_digest', ?2)
         WHERE seed_id = ?3 AND capture_phase = ?4
           AND family = 'turn' AND record_id = ?5",
    )?;
    struct EligibilityRepair {
        seed_id: String,
        capture_phase: String,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            let drift = classify_terminal_turn_fingerprint_drift(
                &row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?.as_deref(),
                row.get(5)?,
                &row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?.as_deref(),
                row.get::<_, Option<String>>(8)?.as_deref(),
                &row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?.as_deref(),
            )?;
            match drift {
                TerminalTurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(EligibilityRepair {
                    seed_id: cursor.0.clone(),
                    capture_phase: cursor.1.clone(),
                    record_id: cursor.2.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TerminalTurnFingerprintDrift::NotAttributable => {
                    counters.non_v124_eligibility += 1;
                    tracing::warn!(
                        seed_id = %cursor.0,
                        turn_id = %cursor.2,
                        "input_evidence_eligibility Turn fingerprint drift is not attributable to terminalization; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_bytes,
                pending.payload_digest,
                pending.seed_id,
                pending.capture_phase,
                pending.record_id
            ])?;
            counters.repaired_terminal_turn_eligibility += 1;
        }
    }
}

fn repair_terminal_turn_fingerprints_seed_recovery(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    let mut scan = transaction.prepare(
        "SELECT n.seed_id, n.record_id, n.fingerprint_json,
                json_extract(n.fingerprint_json, '$.frozen_payload_digest'),
                r.turn_index, r.created_at, r.owner_kind, r.owner_id, r.payload_json,
                CASE WHEN json_valid(r.payload_json)
                          AND json_extract(r.payload_json, '$.terminal') IS NOT NULL
                     THEN json_remove(r.payload_json, '$.terminal') END
         FROM input_evidence_seed_recovery_current n
         JOIN episode_continuity_seeds s ON s.seed_id = n.seed_id
         JOIN turn_records r
           ON r.agent_id = s.agent_id AND r.turn_id = n.record_id
         WHERE n.family = 'turn'
           AND (n.seed_id, n.record_id) > (?1, ?2)
           AND CASE WHEN json_valid(n.fingerprint_json)
               THEN COALESCE(json_extract(n.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(r.payload_json AS BLOB))
               ELSE 1 END
         ORDER BY n.seed_id, n.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_seed_recovery_current
         SET fingerprint_json = json_set(
               fingerprint_json,
               '$.payload_bytes', ?1,
               '$.frozen_payload_digest', ?2)
         WHERE seed_id = ?3 AND family = 'turn' AND record_id = ?4",
    )?;
    struct SeedRecoveryRepair {
        seed_id: String,
        record_id: String,
        payload_bytes: i64,
        payload_digest: String,
    }
    let mut cursor = (String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?);
            advanced = true;
            let drift = classify_terminal_turn_fingerprint_drift(
                &row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?.as_deref(),
                row.get(4)?,
                &row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?.as_deref(),
                row.get::<_, Option<String>>(7)?.as_deref(),
                &row.get::<_, String>(8)?,
                row.get::<_, Option<String>>(9)?.as_deref(),
            )?;
            match drift {
                TerminalTurnFingerprintDrift::Repair {
                    payload_bytes,
                    payload_digest,
                } => repairs.push(SeedRecoveryRepair {
                    seed_id: cursor.0.clone(),
                    record_id: cursor.1.clone(),
                    payload_bytes,
                    payload_digest,
                }),
                TerminalTurnFingerprintDrift::NotAttributable => {
                    counters.non_v124_seed_recovery += 1;
                    tracing::warn!(
                        seed_id = %cursor.0,
                        turn_id = %cursor.1,
                        "input_evidence_seed_recovery_current Turn fingerprint drift is not attributable to terminalization; leaving the row unchanged"
                    );
                }
            }
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.payload_bytes,
                pending.payload_digest,
                pending.seed_id,
                pending.record_id
            ])?;
            counters.repaired_terminal_turn_seed_recovery += 1;
        }
    }
}

/// The WorkExecution fingerprint shape admission recomputes, mirroring
/// `runtime_db::input_evidence_snapshot::fingerprint_on` for family
/// `work_execution` (and the v119 migration's reconstruction).
fn repair_tool_work_execution_fingerprint(
    revision: i64,
    generation: i64,
    lifecycle: &str,
    payload: &str,
) -> serde_json::Value {
    serde_json::json!({
        "content_hash": null,
        "sequence": null,
        "turn_index": null,
        "created_at": "",
        "owner_kind": null,
        "owner_id": null,
        "revision_marker": format!("{revision}:{generation}:{lifecycle}"),
        "payload_bytes": payload.len(),
        "related_turn_id": null,
    })
}

/// The durable `work_item_source_revision_reconciled` audit record pins the
/// exact (pre-repair, post-repair) revision pair the tool applied. Only the
/// record whose post-repair revision matches the current row counts: any
/// later state changes make the stored fingerprint unattributable here.
fn repair_reconcile_revision_pair_tx(
    transaction: &Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    current_revision: i64,
) -> Result<Option<(i64, i64)>> {
    use rusqlite::OptionalExtension;
    if !table_exists_tx(transaction, "audit_events")? {
        return Ok(None);
    }
    Ok(transaction
        .query_row(
            "SELECT json_extract(data_json, '$.data.source_revision'),
                    json_extract(data_json, '$.data.durable_revision')
             FROM audit_events
             WHERE agent_id = ?1 AND kind = 'work_item_source_revision_reconciled'
               AND json_extract(data_json, '$.data.work_item_id') = ?2
               AND json_extract(data_json, '$.data.durable_revision') = ?3
             ORDER BY event_seq DESC
             LIMIT 1",
            params![agent_id, work_item_id, current_revision],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?)
}

/// Reproduce the pre-repair payload: the tool's rewrite substitutes exactly
/// the `$.source_revision` value, so substituting the audit record's old
/// value back reproduces the pre-repair bytes (SQLite re-serializes the
/// serde-encoded document compactly, byte-identical to the tool's own
/// rewrite). Rows the shape cannot verify stay unattributable.
fn repair_tool_pre_repair_payload_tx(
    transaction: &Transaction<'_>,
    payload: &str,
    old_revision: i64,
) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    let rewritten: Option<Option<String>> = transaction
        .query_row(
            "SELECT CASE WHEN json_valid(?2) THEN json_set(?2, '$.source_revision', ?1) END",
            params![old_revision, payload],
            |row| row.get(0),
        )
        .optional()?;
    Ok(rewritten.flatten())
}

/// Rebuild the repair tool's pre-rewrite proof from durable state, v119
/// semantics: the audit record pins the revision pair, the re-substituted
/// payload reproduces the frozen bytes, and the caller compares the stored
/// fingerprint against this reconstruction byte-for-byte.
fn rebuild_repair_tool_pre_repair_proof_tx(
    transaction: &Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    source_revision: i64,
    generation: i64,
    lifecycle_state: &str,
    payload: &str,
) -> Result<Option<(serde_json::Value, String)>> {
    let Some((old_revision, _)) =
        repair_reconcile_revision_pair_tx(transaction, agent_id, work_item_id, source_revision)?
    else {
        return Ok(None);
    };
    let Some(pre_payload) = repair_tool_pre_repair_payload_tx(transaction, payload, old_revision)?
    else {
        return Ok(None);
    };
    Ok(Some((
        repair_tool_work_execution_fingerprint(
            old_revision,
            generation,
            lifecycle_state,
            &pre_payload,
        ),
        bytes_sha256_hex(pre_payload.as_bytes()),
    )))
}

fn repair_repair_tool_work_execution_fingerprints_current(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    // Candidate gate: payload-length drift, or a frozen revision_marker
    // that no longer describes the row. The repair tool's rewrite changes
    // only `$.source_revision`, so same-digit rewrites (1->2) keep the byte
    // length and only the marker exposes them; rows passing the gate are
    // still byte-verified in Rust before any update.
    let mut scan = transaction.prepare(
        "SELECT c.agent_id, c.identity_incarnation, c.record_id,
                c.fingerprint_json, c.content_digest,
                w.source_revision, w.generation, w.lifecycle_state, w.payload_json
         FROM input_evidence_current c
         JOIN execution_protocol_work_items w
           ON w.agent_id = c.agent_id AND w.work_item_id = c.record_id
         WHERE c.family = 'work_execution' AND c.availability = 'present'
           AND (c.agent_id, c.identity_incarnation, c.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(c.fingerprint_json)
               THEN COALESCE(json_extract(c.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(w.payload_json AS BLOB))
                    OR json_extract(c.fingerprint_json, '$.revision_marker')
                       IS NOT (w.source_revision || ':' || w.generation || ':'
                               || w.lifecycle_state)
               ELSE 1 END
         ORDER BY c.agent_id, c.identity_incarnation, c.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_current
         SET fingerprint_json = ?4, content_digest = ?5
         WHERE agent_id = ?1 AND identity_incarnation = ?2
           AND family = 'work_execution' AND record_id = ?3
           AND availability = 'present'
           AND fingerprint_json = ?6 AND content_digest = ?7",
    )?;
    struct CurrentRepair {
        agent_id: String,
        identity_incarnation: i64,
        record_id: String,
        new_fingerprint_json: String,
        new_digest: String,
        stored_fingerprint_json: String,
        pre_repair_digest: String,
    }
    let mut cursor = (String::new(), 0_i64, String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            let agent_id: String = cursor.0.clone();
            let stored_fingerprint_json: String = row.get(3)?;
            let stored_digest: Option<String> = row.get(4)?;
            let source_revision: i64 = row.get(5)?;
            let generation: i64 = row.get(6)?;
            let lifecycle_state: String = row.get(7)?;
            let payload: String = row.get(8)?;
            let pre_repair = rebuild_repair_tool_pre_repair_proof_tx(
                transaction,
                &agent_id,
                &cursor.2,
                source_revision,
                generation,
                &lifecycle_state,
                &payload,
            )?;
            let (Some((pre_fingerprint, pre_digest)), Ok(stored)) = (
                pre_repair,
                serde_json::from_str::<serde_json::Value>(&stored_fingerprint_json),
            ) else {
                counters.non_v124_current += 1;
                tracing::warn!(
                    agent_id = %cursor.0,
                    work_item_id = %cursor.2,
                    "input_evidence_current WorkExecution fingerprint drift is not attributable to the source-revision repair tool; leaving the row unchanged"
                );
                continue;
            };
            if stored != pre_fingerprint || stored_digest.as_deref() != Some(pre_digest.as_str()) {
                counters.non_v124_current += 1;
                tracing::warn!(
                    agent_id = %cursor.0,
                    work_item_id = %cursor.2,
                    "input_evidence_current WorkExecution fingerprint does not byte-match the reconstructed pre-repair proof; leaving the row unchanged"
                );
                continue;
            }
            repairs.push(CurrentRepair {
                agent_id,
                identity_incarnation: cursor.1,
                record_id: cursor.2.clone(),
                new_fingerprint_json: repair_tool_work_execution_fingerprint(
                    source_revision,
                    generation,
                    &lifecycle_state,
                    &payload,
                )
                .to_string(),
                new_digest: bytes_sha256_hex(payload.as_bytes()),
                stored_fingerprint_json,
                pre_repair_digest: pre_digest,
            });
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.agent_id,
                pending.identity_incarnation,
                pending.record_id,
                pending.new_fingerprint_json,
                pending.new_digest,
                pending.stored_fingerprint_json,
                pending.pre_repair_digest
            ])?;
            counters.repaired_repair_tool_work_execution_current += 1;
        }
    }
}

fn repair_repair_tool_work_execution_fingerprints_eligibility(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    let mut scan = transaction.prepare(
        "SELECT e.seed_id, e.capture_phase, e.record_id, e.fingerprint_json,
                s.agent_id,
                w.source_revision, w.generation, w.lifecycle_state, w.payload_json
         FROM input_evidence_eligibility e
         JOIN episode_continuity_seeds s ON s.seed_id = e.seed_id
         JOIN execution_protocol_work_items w
           ON w.agent_id = s.agent_id AND w.work_item_id = e.record_id
         WHERE e.family = 'work_execution'
           AND (e.seed_id, e.capture_phase, e.record_id) > (?1, ?2, ?3)
           AND CASE WHEN json_valid(e.fingerprint_json)
               THEN COALESCE(json_extract(e.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(w.payload_json AS BLOB))
                    OR json_extract(e.fingerprint_json, '$.revision_marker')
                       IS NOT (w.source_revision || ':' || w.generation || ':'
                               || w.lifecycle_state)
               ELSE 1 END
         ORDER BY e.seed_id, e.capture_phase, e.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_eligibility
         SET fingerprint_json = ?4
         WHERE seed_id = ?1 AND capture_phase = ?2
           AND family = 'work_execution' AND record_id = ?3
           AND fingerprint_json = ?5",
    )?;
    struct EligibilityRepair {
        seed_id: String,
        capture_phase: String,
        record_id: String,
        new_fingerprint_json: String,
        stored_fingerprint_json: String,
    }
    let mut cursor = (String::new(), String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1, cursor.2])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?, row.get(2)?);
            advanced = true;
            let agent_id: String = row.get(4)?;
            let stored_fingerprint_json: String = row.get(3)?;
            let source_revision: i64 = row.get(5)?;
            let generation: i64 = row.get(6)?;
            let lifecycle_state: String = row.get(7)?;
            let payload: String = row.get(8)?;
            let pre_repair = rebuild_repair_tool_pre_repair_proof_tx(
                transaction,
                &agent_id,
                &cursor.2,
                source_revision,
                generation,
                &lifecycle_state,
                &payload,
            )?;
            let (Some((mut pre_fingerprint, pre_digest)), Ok(stored)) = (
                pre_repair,
                serde_json::from_str::<serde_json::Value>(&stored_fingerprint_json),
            ) else {
                counters.non_v124_eligibility += 1;
                tracing::warn!(
                    seed_id = %cursor.0,
                    work_item_id = %cursor.2,
                    "input_evidence_eligibility WorkExecution fingerprint drift is not attributable to the source-revision repair tool; leaving the row unchanged"
                );
                continue;
            };
            pre_fingerprint["frozen_payload_digest"] = serde_json::json!(pre_digest);
            if stored != pre_fingerprint {
                counters.non_v124_eligibility += 1;
                tracing::warn!(
                    seed_id = %cursor.0,
                    work_item_id = %cursor.2,
                    "input_evidence_eligibility WorkExecution fingerprint does not byte-match the reconstructed pre-repair proof; leaving the row unchanged"
                );
                continue;
            }
            let mut post_fingerprint = repair_tool_work_execution_fingerprint(
                source_revision,
                generation,
                &lifecycle_state,
                &payload,
            );
            post_fingerprint["frozen_payload_digest"] =
                serde_json::json!(bytes_sha256_hex(payload.as_bytes()));
            repairs.push(EligibilityRepair {
                seed_id: cursor.0.clone(),
                capture_phase: cursor.1.clone(),
                record_id: cursor.2.clone(),
                new_fingerprint_json: post_fingerprint.to_string(),
                stored_fingerprint_json,
            });
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.seed_id,
                pending.capture_phase,
                pending.record_id,
                pending.new_fingerprint_json,
                pending.stored_fingerprint_json
            ])?;
            counters.repaired_repair_tool_work_execution_eligibility += 1;
        }
    }
}

fn repair_repair_tool_work_execution_fingerprints_seed_recovery(
    transaction: &Transaction<'_>,
    counters: &mut TerminalAndRepairToolFingerprintRepairCounters,
) -> Result<()> {
    let mut scan = transaction.prepare(
        "SELECT n.seed_id, n.record_id, n.fingerprint_json, s.agent_id,
                w.source_revision, w.generation, w.lifecycle_state, w.payload_json
         FROM input_evidence_seed_recovery_current n
         JOIN episode_continuity_seeds s ON s.seed_id = n.seed_id
         JOIN execution_protocol_work_items w
           ON w.agent_id = s.agent_id AND w.work_item_id = n.record_id
         WHERE n.family = 'work_execution'
           AND (n.seed_id, n.record_id) > (?1, ?2)
           AND CASE WHEN json_valid(n.fingerprint_json)
               THEN COALESCE(json_extract(n.fingerprint_json, '$.payload_bytes'), -1)
                    <> length(CAST(w.payload_json AS BLOB))
                    OR json_extract(n.fingerprint_json, '$.revision_marker')
                       IS NOT (w.source_revision || ':' || w.generation || ':'
                               || w.lifecycle_state)
               ELSE 1 END
         ORDER BY n.seed_id, n.record_id
         LIMIT 128",
    )?;
    let mut repair = transaction.prepare(
        "UPDATE input_evidence_seed_recovery_current
         SET fingerprint_json = ?3
         WHERE seed_id = ?1 AND family = 'work_execution' AND record_id = ?2
           AND fingerprint_json = ?4",
    )?;
    struct SeedRecoveryRepair {
        seed_id: String,
        record_id: String,
        new_fingerprint_json: String,
        stored_fingerprint_json: String,
    }
    let mut cursor = (String::new(), String::new());
    loop {
        let mut repairs = Vec::new();
        let mut rows = scan.query(params![cursor.0, cursor.1])?;
        let mut advanced = false;
        while let Some(row) = rows.next()? {
            cursor = (row.get(0)?, row.get(1)?);
            advanced = true;
            let agent_id: String = row.get(3)?;
            let stored_fingerprint_json: String = row.get(2)?;
            let source_revision: i64 = row.get(4)?;
            let generation: i64 = row.get(5)?;
            let lifecycle_state: String = row.get(6)?;
            let payload: String = row.get(7)?;
            let pre_repair = rebuild_repair_tool_pre_repair_proof_tx(
                transaction,
                &agent_id,
                &cursor.1,
                source_revision,
                generation,
                &lifecycle_state,
                &payload,
            )?;
            let (Some((mut pre_fingerprint, pre_digest)), Ok(stored)) = (
                pre_repair,
                serde_json::from_str::<serde_json::Value>(&stored_fingerprint_json),
            ) else {
                counters.non_v124_seed_recovery += 1;
                tracing::warn!(
                    seed_id = %cursor.0,
                    work_item_id = %cursor.1,
                    "input_evidence_seed_recovery_current WorkExecution fingerprint drift is not attributable to the source-revision repair tool; leaving the row unchanged"
                );
                continue;
            };
            pre_fingerprint["frozen_payload_digest"] = serde_json::json!(pre_digest);
            if stored != pre_fingerprint {
                counters.non_v124_seed_recovery += 1;
                tracing::warn!(
                    seed_id = %cursor.0,
                    work_item_id = %cursor.1,
                    "input_evidence_seed_recovery_current WorkExecution fingerprint does not byte-match the reconstructed pre-repair proof; leaving the row unchanged"
                );
                continue;
            }
            let mut post_fingerprint = repair_tool_work_execution_fingerprint(
                source_revision,
                generation,
                &lifecycle_state,
                &payload,
            );
            post_fingerprint["frozen_payload_digest"] =
                serde_json::json!(bytes_sha256_hex(payload.as_bytes()));
            repairs.push(SeedRecoveryRepair {
                seed_id: cursor.0.clone(),
                record_id: cursor.1.clone(),
                new_fingerprint_json: post_fingerprint.to_string(),
                stored_fingerprint_json,
            });
        }
        drop(rows);
        if !advanced {
            return Ok(());
        }
        for pending in repairs {
            repair.execute(params![
                pending.seed_id,
                pending.record_id,
                pending.new_fingerprint_json,
                pending.stored_fingerprint_json
            ])?;
            counters.repaired_repair_tool_work_execution_seed_recovery += 1;
        }
    }
}

fn ensure_conversation_read_model_phase1_schema(transaction: &Transaction<'_>) -> Result<()> {
    transaction.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS conversation_turn_revisions (
  agent_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  summary_revision INTEGER NOT NULL CHECK (summary_revision > 0),
  detail_revision INTEGER NOT NULL CHECK (detail_revision > 0),
  result_settled INTEGER NOT NULL DEFAULT 0 CHECK (result_settled IN (0, 1)),
  updated_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, turn_id)
);

CREATE TABLE IF NOT EXISTS conversation_source_revisions (
  source_kind TEXT NOT NULL,
  source_id TEXT NOT NULL,
  agent_id TEXT NOT NULL,
  turn_id TEXT,
  activity_seq INTEGER,
  revision INTEGER NOT NULL CHECK (revision > 0),
  updated_at TEXT NOT NULL,
  PRIMARY KEY (source_kind, source_id)
);

CREATE TABLE IF NOT EXISTS conversation_input_assignments (
  message_id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision > 0),
  assigned_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_conversation_sources_agent_turn
  ON conversation_source_revisions(agent_id, turn_id, source_kind, source_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_conversation_sources_activity_seq
  ON conversation_source_revisions(activity_seq)
  WHERE activity_seq IS NOT NULL;
DROP INDEX IF EXISTS idx_conversation_sources_agent_turn_activity;
CREATE INDEX idx_conversation_sources_agent_turn_activity
  ON conversation_source_revisions(
    agent_id, turn_id, activity_seq DESC, (source_kind || ':' || source_id) DESC
  );
CREATE INDEX IF NOT EXISTS idx_conversation_input_assignments_agent_turn
  ON conversation_input_assignments(agent_id, turn_id, message_id);
"#,
    )?;

    for (table, sql) in [
        (
            "turn_records",
            "CREATE INDEX IF NOT EXISTS idx_turn_records_agent_keyset
               ON turn_records(agent_id, turn_index DESC, turn_id DESC);",
        ),
        (
            "messages",
            "CREATE INDEX IF NOT EXISTS idx_messages_agent_turn_order
               ON messages(agent_id, turn_id, created_at, evidence_id);",
        ),
        (
            "transcript_entries",
            "CREATE INDEX IF NOT EXISTS idx_transcript_entries_agent_turn_order
               ON transcript_entries(agent_id, turn_id, created_at, evidence_id);",
        ),
        (
            "tool_executions",
            "CREATE INDEX IF NOT EXISTS idx_tool_executions_agent_turn_order
               ON tool_executions(agent_id, turn_id, created_at, evidence_id);",
        ),
        (
            "wait_conditions",
            "CREATE INDEX IF NOT EXISTS idx_wait_conditions_agent_turn_order
               ON wait_conditions(agent_id, last_turn_id, created_at, wait_condition_id);",
        ),
        (
            "queue_entries",
            "CREATE INDEX IF NOT EXISTS idx_queue_entries_agent_pending
               ON queue_entries(agent_id, status, created_at, message_id)
               WHERE status IN ('queued', 'dequeued');",
        ),
    ] {
        if table_exists_tx(transaction, table)? {
            transaction.execute_batch(sql)?;
        }
    }

    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if table_exists_tx(transaction, "turn_records")? {
        let result_settled = if table_exists_tx(transaction, "delivery_summaries")? {
            "json_extract(payload_json, '$.terminal.no_brief_reason') IS NOT NULL
             OR EXISTS (
               SELECT 1
               FROM delivery_summaries
               WHERE delivery_summaries.agent_id = turn_records.agent_id
                 AND delivery_summaries.turn_id = turn_records.turn_id
             )"
        } else {
            "json_extract(payload_json, '$.terminal.no_brief_reason') IS NOT NULL"
        };
        // v0.30 persisted the terminal turn after its final brief, without a
        // delivery summary. Require both that sealed linkage and canonical
        // terminal evidence; a terminal or an early/ACK brief alone is not proof.
        let legacy_result_settled = if table_exists_tx(transaction, "briefs")? {
            "json_extract(turn_records.payload_json, '$.terminal.kind') =
               turn_records.terminal_kind
             AND json_type(turn_records.payload_json, '$.produced_brief_ids') = 'array'
             AND EXISTS (
               SELECT 1
               FROM json_each(turn_records.payload_json, '$.produced_brief_ids') AS produced
               JOIN briefs ON briefs.evidence_id = produced.value
               WHERE produced.type = 'text'
                 AND briefs.agent_id = turn_records.agent_id
                 AND briefs.turn_id = turn_records.turn_id
                 AND briefs.kind IN ('result', 'failure')
             )"
        } else {
            "0"
        };
        transaction.execute_batch(&format!(
            "INSERT OR IGNORE INTO conversation_turn_revisions (
               agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at
             )
             SELECT agent_id, turn_id, 1, 1,
                    CASE WHEN ({result_settled}) OR ({legacy_result_settled})
                         THEN 1 ELSE 0 END,
                    COALESCE(completed_at, created_at)
             FROM turn_records;

             INSERT OR IGNORE INTO conversation_input_assignments (
               message_id, agent_id, turn_id, revision, assigned_at
             )
             SELECT input.value, turns.agent_id,
                    CASE
                      WHEN json_extract(
                             turns.payload_json,
                             '$.replay.source_message_id'
                           ) = input.value
                       AND json_type(
                             turns.payload_json,
                             '$.replay.source_turn_id'
                           ) = 'text'
                      THEN json_extract(
                             turns.payload_json,
                             '$.replay.source_turn_id'
                           )
                      ELSE turns.turn_id
                    END,
                    1, turns.created_at
             FROM turn_records AS turns,
                  json_each(turns.payload_json, '$.input_message_ids') AS input
             WHERE input.type = 'text'
             ORDER BY
               CASE
                 WHEN json_extract(
                        turns.payload_json,
                        '$.replay.source_message_id'
                      ) = input.value
                  AND json_type(
                        turns.payload_json,
                        '$.replay.source_turn_id'
                      ) = 'text'
                 THEN 0
                 ELSE 1
               END,
               turns.turn_index,
               turns.created_at,
               turns.turn_id;"
        ))?;
        repair_conversation_input_assignments(transaction)?;
    }
    for (table, sql) in [
        (
            "messages",
            "SELECT 'operator', messages.evidence_id, messages.agent_id,
                    assignments.turn_id, NULL, 1, messages.created_at
             FROM messages
             LEFT JOIN conversation_input_assignments AS assignments
               ON assignments.message_id = messages.evidence_id",
        ),
        (
            "queue_entries",
            "SELECT 'operator', queue_entries.message_id, queue_entries.agent_id,
                    assignments.turn_id, NULL, 1, queue_entries.updated_at
             FROM queue_entries
             LEFT JOIN conversation_input_assignments AS assignments
               ON assignments.message_id = queue_entries.message_id",
        ),
        (
            "transcript_entries",
            "SELECT CASE WHEN kind = 'runtime_failure' THEN 'error' ELSE 'assistant' END,
                    evidence_id, agent_id, turn_id, NULL, 1, created_at
             FROM transcript_entries
             WHERE kind IN ('assistant_round', 'subagent_assistant_round', 'runtime_failure')",
        ),
        (
            "tool_executions",
            "SELECT 'tool', evidence_id, agent_id, turn_id, NULL, 1, created_at
             FROM tool_executions",
        ),
        (
            "wait_conditions",
            "SELECT 'wait', wait_condition_id, agent_id, last_turn_id, NULL, 1, updated_at
             FROM wait_conditions",
        ),
    ] {
        if table_exists_tx(transaction, table)? {
            transaction.execute_batch(&format!(
                "INSERT OR IGNORE INTO conversation_source_revisions (
                   source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at
                 ) {sql};"
            ))?;
        }
    }
    transaction.execute(
        "UPDATE conversation_source_revisions
         SET activity_seq = rowid
         WHERE activity_seq IS NULL",
        [],
    )?;
    transaction.execute(
        "UPDATE conversation_turn_revisions
         SET updated_at = ?1
         WHERE updated_at = ''",
        [&now],
    )?;
    Ok(())
}

fn repair_orphaned_conversation_input_assignments(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "turn_records")?
        || !table_exists_tx(transaction, "conversation_input_assignments")?
    {
        return Ok(());
    }
    let repaired_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    transaction.execute_batch(
        r#"
DROP TABLE IF EXISTS temp.conversation_orphan_assignment_repairs;
CREATE TEMP TABLE conversation_orphan_assignment_repairs AS
WITH orphan AS (
  SELECT assignment.message_id,
         assignment.agent_id,
         assignment.turn_id AS orphan_turn_id
  FROM conversation_input_assignments AS assignment
  LEFT JOIN turn_records AS assigned_turn
    ON assigned_turn.agent_id = assignment.agent_id
   AND assigned_turn.turn_id = assignment.turn_id
  WHERE assigned_turn.turn_id IS NULL
),
candidate AS (
  SELECT orphan.message_id,
         orphan.agent_id,
         replay_turn.turn_id AS candidate_turn_id,
         replay_turn.created_at AS candidate_created_at
  FROM orphan
  JOIN turn_records AS replay_turn
    ON replay_turn.agent_id = orphan.agent_id
   AND json_type(
         CASE WHEN json_valid(replay_turn.payload_json)
              THEN replay_turn.payload_json ELSE '{}' END,
         '$.replay.source_message_id'
       ) = 'text'
   AND json_extract(replay_turn.payload_json, '$.replay.source_message_id') =
       orphan.message_id
   AND EXISTS (
         SELECT 1
         FROM json_each(
           CASE WHEN json_valid(replay_turn.payload_json)
                THEN replay_turn.payload_json ELSE '{}' END,
           '$.input_message_ids'
         ) AS input
         WHERE input.type = 'text' AND input.value = orphan.message_id
       )
)
SELECT orphan.message_id,
       orphan.agent_id,
       orphan.orphan_turn_id,
       COUNT(candidate.candidate_turn_id) AS candidate_count,
       CASE WHEN COUNT(candidate.candidate_turn_id) = 1
            THEN MIN(candidate.candidate_turn_id) END AS candidate_turn_id,
       CASE WHEN COUNT(candidate.candidate_turn_id) = 1
            THEN MIN(candidate.candidate_created_at) END AS candidate_created_at
FROM orphan
LEFT JOIN candidate
  ON candidate.message_id = orphan.message_id
 AND candidate.agent_id = orphan.agent_id
GROUP BY orphan.message_id, orphan.agent_id, orphan.orphan_turn_id;
"#,
    )?;
    let orphan_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM conversation_orphan_assignment_repairs",
        [],
        |row| row.get(0),
    )?;
    let repaired_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM conversation_orphan_assignment_repairs
         WHERE candidate_count = 1",
        [],
        |row| row.get(0),
    )?;
    let discarded_count = orphan_count - repaired_count;
    transaction.execute(
        r#"
UPDATE conversation_input_assignments
SET turn_id = (
      SELECT repair.candidate_turn_id
      FROM conversation_orphan_assignment_repairs AS repair
      WHERE repair.message_id = conversation_input_assignments.message_id
    ),
    revision = revision + 1,
    assigned_at = COALESCE(
      (SELECT repair.candidate_created_at
       FROM conversation_orphan_assignment_repairs AS repair
       WHERE repair.message_id = conversation_input_assignments.message_id),
      assigned_at
    )
WHERE message_id IN (
  SELECT message_id
  FROM conversation_orphan_assignment_repairs
  WHERE candidate_count = 1
)
"#,
        [],
    )?;
    transaction.execute(
        r#"
INSERT INTO conversation_source_revisions (
  source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at
)
SELECT 'operator', repair.message_id, repair.agent_id,
       repair.candidate_turn_id, NULL, 1, ?1
FROM conversation_orphan_assignment_repairs AS repair
WHERE repair.candidate_count = 1
ON CONFLICT(source_kind, source_id) DO UPDATE SET
  agent_id = excluded.agent_id,
  turn_id = excluded.turn_id,
  revision = conversation_source_revisions.revision + 1,
  updated_at = excluded.updated_at
"#,
        [&repaired_at],
    )?;
    transaction.execute(
        r#"
INSERT INTO conversation_turn_revisions (
  agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at
)
SELECT repair.agent_id, repair.candidate_turn_id, 1, 1, 0, ?1
FROM conversation_orphan_assignment_repairs AS repair
WHERE repair.candidate_count = 1
ON CONFLICT(agent_id, turn_id) DO UPDATE SET
  summary_revision = conversation_turn_revisions.summary_revision + 1,
  detail_revision = conversation_turn_revisions.detail_revision + 1,
  updated_at = excluded.updated_at
"#,
        [&repaired_at],
    )?;
    transaction.execute(
        r#"
UPDATE conversation_source_revisions
SET turn_id = NULL,
    revision = revision + 1,
    updated_at = ?1
WHERE source_kind = 'operator'
  AND source_id IN (
    SELECT message_id
    FROM conversation_orphan_assignment_repairs
    WHERE candidate_count != 1
  )
"#,
        [&repaired_at],
    )?;
    transaction.execute(
        "DELETE FROM conversation_input_assignments
         WHERE message_id IN (
           SELECT message_id
           FROM conversation_orphan_assignment_repairs
           WHERE candidate_count != 1
         )",
        [],
    )?;
    transaction.execute_batch("DROP TABLE conversation_orphan_assignment_repairs;")?;
    tracing::info!(
        migration_version = OBSERVER_SYNC_LEGACY_RECONCILE_VERSION,
        migration_name = OBSERVER_SYNC_LEGACY_RECONCILE_NAME,
        orphan_count,
        repaired_count,
        discarded_count,
        "reconciled orphaned conversation input assignments"
    );
    Ok(())
}

fn reconcile_legacy_archived_identities(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "agent_identities")? {
        return Ok(());
    }
    transaction.execute_batch(
        r#"
DROP TABLE IF EXISTS temp.legacy_archived_identity_reconcile;
CREATE TEMP TABLE legacy_archived_identity_reconcile AS
SELECT agent_id,
       COALESCE(archived_at, updated_at) AS retired_at
FROM agent_identities
WHERE status = 'archived';

UPDATE agent_identities
SET status = 'deleted',
    archived_at = COALESCE(archived_at, updated_at),
    payload_json = CASE
      WHEN json_valid(payload_json)
      THEN json_set(payload_json, '$.status', 'deleted')
      ELSE payload_json
    END
WHERE agent_id IN (
  SELECT agent_id FROM legacy_archived_identity_reconcile
);
"#,
    )?;
    if table_exists_tx(transaction, "agent_identity_reservations")? {
        transaction.execute_batch(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (
  agent_id, reservation_state, reserved_at, retired_at, source
)
SELECT legacy.agent_id, 'retired',
       COALESCE(identity.created_at, legacy.retired_at),
       legacy.retired_at,
       'migration:legacy-archived'
FROM legacy_archived_identity_reconcile AS legacy
JOIN agent_identities AS identity ON identity.agent_id = legacy.agent_id;

UPDATE agent_identity_reservations
SET reservation_state = 'retired',
    retired_at = COALESCE(
      retired_at,
      (SELECT legacy.retired_at
       FROM legacy_archived_identity_reconcile AS legacy
       WHERE legacy.agent_id = agent_identity_reservations.agent_id)
    )
WHERE agent_id IN (
  SELECT agent_id FROM legacy_archived_identity_reconcile
);
"#,
        )?;
    }
    let reconciled_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM legacy_archived_identity_reconcile",
        [],
        |row| row.get(0),
    )?;
    transaction.execute_batch("DROP TABLE legacy_archived_identity_reconcile;")?;
    tracing::info!(
        migration_version = OBSERVER_SYNC_LEGACY_RECONCILE_VERSION,
        migration_name = OBSERVER_SYNC_LEGACY_RECONCILE_NAME,
        reconciled_count,
        "canonicalized legacy archived identities"
    );
    Ok(())
}

fn repair_conversation_input_assignments(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "turn_records")?
        || !table_exists_tx(transaction, "conversation_input_assignments")?
    {
        return Ok(());
    }
    tracing::info!(
        migration_version = 66,
        migration_name = "conversation_input_assignment_repair",
        stage = "scan_replay_provenance",
        "repairing conversation input assignments"
    );
    transaction.execute_batch(&format!(
        r#"
DROP TABLE IF EXISTS temp.conversation_replay_input_sources;
DROP TABLE IF EXISTS temp.conversation_replay_conflicting_messages;
CREATE TEMP TABLE conversation_replay_input_sources AS
WITH replay AS (
{CONVERSATION_REPLAY_INPUT_SOURCE_SELECT_SQL}
)
SELECT
  replay.*,
  CASE
    WHEN COALESCE(replay.message_id_is_text, 0) = 0
      OR COALESCE(replay.source_turn_id_is_text, 0) = 0
      OR TRIM(COALESCE(replay.message_id, '')) = ''
      OR TRIM(COALESCE(replay.canonical_turn_id, '')) = ''
      THEN 'incomplete_provenance'
    WHEN NOT EXISTS (
      SELECT 1
      FROM json_each(
        replay_turn.payload_json, '$.input_message_ids'
      ) AS input
      WHERE input.type = 'text'
        AND input.value = replay.message_id
    )
      THEN 'replay_missing_input'
    WHEN source_turn.turn_id IS NULL
      THEN 'missing_source_turn'
    WHEN source_turn.agent_id <> replay.agent_id
      THEN 'cross_agent_source'
    WHEN NOT EXISTS (
      SELECT 1
      FROM json_each(
        source_turn.payload_json, '$.input_message_ids'
      ) AS input
      WHERE input.type = 'text'
        AND input.value = replay.message_id
    )
      THEN 'source_missing_input'
    ELSE NULL
  END AS invalid_reason
FROM replay
JOIN turn_records AS replay_turn
  ON replay_turn.turn_id = replay.replay_turn_id
LEFT JOIN turn_records AS source_turn
  ON source_turn.turn_id = replay.canonical_turn_id;

CREATE INDEX conversation_replay_input_sources_message
  ON conversation_replay_input_sources(message_id);
CREATE INDEX conversation_replay_input_sources_source_turn
  ON conversation_replay_input_sources(canonical_turn_id);
"#,
    ))?;
    let replay_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM conversation_replay_input_sources",
        [],
        |row| row.get(0),
    )?;
    tracing::info!(
        migration_version = 66,
        migration_name = "conversation_input_assignment_repair",
        stage = "validate_replay_provenance",
        replay_count,
        "repairing conversation input assignments"
    );
    let (
        invalid_replay_count,
        incomplete_provenance_count,
        replay_missing_input_count,
        missing_source_turn_count,
        cross_agent_source_count,
        source_missing_input_count,
    ): (i64, i64, i64, i64, i64, i64) = transaction.query_row(
        "SELECT
           COUNT(*) FILTER (WHERE invalid_reason IS NOT NULL),
           COUNT(*) FILTER (WHERE invalid_reason = 'incomplete_provenance'),
           COUNT(*) FILTER (WHERE invalid_reason = 'replay_missing_input'),
           COUNT(*) FILTER (WHERE invalid_reason = 'missing_source_turn'),
           COUNT(*) FILTER (WHERE invalid_reason = 'cross_agent_source'),
           COUNT(*) FILTER (WHERE invalid_reason = 'source_missing_input')
         FROM conversation_replay_input_sources",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    if invalid_replay_count > 0 {
        let invalid_samples = transaction
            .prepare(
                "SELECT replay_turn_id || ':' || invalid_reason
                 FROM conversation_replay_input_sources
                 WHERE invalid_reason IS NOT NULL
                 ORDER BY replay_turn_id
                 LIMIT 5",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        tracing::warn!(
            migration_version = 66,
            migration_name = "conversation_input_assignment_repair",
            stage = "discard_invalid_replay_provenance",
            invalid_replay_count,
            incomplete_provenance_count,
            replay_missing_input_count,
            missing_source_turn_count,
            cross_agent_source_count,
            source_missing_input_count,
            samples = %invalid_samples.join(", "),
            "discarding invalid replay provenance during conversation input assignment repair"
        );
        let cleaned_replay_count = transaction.execute(
            "UPDATE turn_records
             SET payload_json = json_remove(payload_json, '$.replay')
             WHERE turn_id IN (
               SELECT replay_turn_id
               FROM conversation_replay_input_sources
               WHERE invalid_reason IS NOT NULL
             )",
            [],
        )?;
        if i64::try_from(cleaned_replay_count)? != invalid_replay_count {
            bail!(
                "conversation input assignment repair classified \
                 {invalid_replay_count} invalid replay records but cleaned \
                 {cleaned_replay_count}"
            );
        }
        transaction.execute(
            "DELETE FROM conversation_replay_input_sources
             WHERE invalid_reason IS NOT NULL",
            [],
        )?;
    }
    transaction.execute_batch(
        "CREATE TEMP TABLE conversation_replay_conflicting_messages AS
         SELECT message_id
         FROM conversation_replay_input_sources
         GROUP BY message_id
         HAVING MIN(agent_id) <> MAX(agent_id)
            OR MIN(canonical_turn_id) <> MAX(canonical_turn_id);

         CREATE UNIQUE INDEX conversation_replay_conflicting_messages_message
           ON conversation_replay_conflicting_messages(message_id);",
    )?;
    let conflicting_message_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM conversation_replay_conflicting_messages",
        [],
        |row| row.get(0),
    )?;
    let skipped_conflicting_replay_count: i64 = transaction.query_row(
        "SELECT COUNT(*)
         FROM conversation_replay_input_sources AS replay
         JOIN conversation_replay_conflicting_messages AS conflict
           ON conflict.message_id = replay.message_id",
        [],
        |row| row.get(0),
    )?;
    if conflicting_message_count > 0 {
        let conflict_samples = transaction
            .prepare(
                "SELECT message_id
                 FROM conversation_replay_conflicting_messages
                 ORDER BY message_id
                 LIMIT 5",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        tracing::warn!(
            migration_version = 66,
            migration_name = "conversation_input_assignment_repair",
            stage = "skip_conflicting_replay_sources",
            conflicting_message_count,
            skipped_conflicting_replay_count,
            samples = %conflict_samples.join(", "),
            "skipping conflicting replay sources during conversation input assignment repair"
        );
        transaction.execute(
            "DELETE FROM conversation_replay_input_sources
             WHERE message_id IN (
               SELECT message_id
               FROM conversation_replay_conflicting_messages
             )",
            [],
        )?;
    }
    let repair_candidate_count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM conversation_replay_input_sources",
        [],
        |row| row.get(0),
    )?;
    tracing::info!(
        migration_version = 66,
        migration_name = "conversation_input_assignment_repair",
        stage = "apply_replay_assignments",
        replay_count,
        invalid_replay_count,
        conflicting_message_count,
        skipped_conflicting_replay_count,
        repair_candidate_count,
        "repairing conversation input assignments"
    );
    let changed_count = transaction.execute(
        r#"
WITH ranked AS (
  SELECT
    message_id,
    agent_id,
    canonical_turn_id,
    assigned_at,
    ROW_NUMBER() OVER (
      PARTITION BY message_id
      ORDER BY
        replay_turn_index,
        assigned_at,
        replay_turn_id
    ) AS candidate_rank
  FROM conversation_replay_input_sources
)
INSERT INTO conversation_input_assignments (
  message_id, agent_id, turn_id, revision, assigned_at
)
SELECT message_id, agent_id, canonical_turn_id, 1, assigned_at
FROM ranked
WHERE candidate_rank = 1
ON CONFLICT(message_id) DO UPDATE SET
  agent_id = excluded.agent_id,
  turn_id = excluded.turn_id,
  revision = conversation_input_assignments.revision + 1,
  assigned_at = excluded.assigned_at
WHERE conversation_input_assignments.agent_id <> excluded.agent_id
   OR conversation_input_assignments.turn_id <> excluded.turn_id;
"#,
        [],
    )?;
    transaction.execute_batch(
        "DROP TABLE conversation_replay_conflicting_messages;
         DROP TABLE conversation_replay_input_sources;",
    )?;
    tracing::info!(
        migration_version = 66,
        migration_name = "conversation_input_assignment_repair",
        stage = "complete",
        replay_count,
        invalid_replay_count,
        conflicting_message_count,
        skipped_conflicting_replay_count,
        repair_candidate_count,
        changed_count,
        "repaired conversation input assignments"
    );
    Ok(())
}

fn ensure_authentication_login_verifier_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "auth_login_transactions")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(auth_login_transactions)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == "code_verifier") {
        transaction.execute_batch(
            "ALTER TABLE auth_login_transactions
             ADD COLUMN code_verifier TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(())
}

fn ensure_authentication_native_redirect_schema(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_tx(transaction, "auth_login_transactions")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(auth_login_transactions)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == "native_redirect_uri") {
        transaction.execute_batch(
            "ALTER TABLE auth_login_transactions
             ADD COLUMN native_redirect_uri TEXT;",
        )?;
    }
    Ok(())
}

/// Adds the event-verification proof columns and mutation triggers. Test and
/// recovery paths can deliberately remove migration records without reverting
/// additive schema, while released-name compatibility paths may omit the
/// historical tables entirely, so every object is discovered before use.
fn ensure_observer_sync_event_verification_proof_schema(
    transaction: &Transaction<'_>,
) -> Result<()> {
    if !table_exists_tx(transaction, "observer_sync_capability_verifications")? {
        return Ok(());
    }
    let columns = transaction
        .prepare("PRAGMA table_info(observer_sync_capability_verifications)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (column, definition) in [
        (
            "verification_version",
            "verification_version INTEGER NOT NULL DEFAULT 0",
        ),
        ("event_log_epoch", "event_log_epoch TEXT"),
        (
            "event_generation",
            "event_generation INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "verified_event_generation",
            // -1 means no inventory proof covers the current mutation generation.
            "verified_event_generation INTEGER NOT NULL DEFAULT -1",
        ),
    ] {
        if !columns.iter().any(|existing| existing == column) {
            transaction.execute_batch(&format!(
                "ALTER TABLE observer_sync_capability_verifications ADD COLUMN {definition};"
            ))?;
        }
    }
    transaction.execute_batch(
        r#"
INSERT OR IGNORE INTO observer_sync_capability_verifications (
  capability, verified, verified_at, detail
) VALUES (
  'event_projection_effect_complete',
  0,
  strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
  '{"stage":"verification-proof-migration"}'
);
"#,
    )?;
    if table_exists_tx(transaction, "audit_events")? {
        transaction.execute_batch(
            r#"
CREATE TRIGGER IF NOT EXISTS audit_events_projection_verification_insert
AFTER INSERT ON audit_events
BEGIN
  UPDATE observer_sync_capability_verifications
  SET event_generation = event_generation + 1
  WHERE capability = 'event_projection_effect_complete';
END;

CREATE TRIGGER IF NOT EXISTS audit_events_projection_verification_update
AFTER UPDATE OF kind, data_json ON audit_events
BEGIN
  UPDATE observer_sync_capability_verifications
  SET event_generation = event_generation + 1
  WHERE capability = 'event_projection_effect_complete';
END;
"#,
        )?;
    }
    Ok(())
}

/// Backfills the immutable `created_event_seq` linkage from historical
/// `brief_created` audit events. A Brief with exactly one candidate event
/// carrying a sequence is linked; zero candidates, multiple candidates, or a
/// candidate without a sequence keep `NULL` linkage and are recorded in
/// `brief_created_linkage_uncertain`, so ambiguous history stays visibly
/// absent instead of silently linked. Brief content and timestamps are
/// never rewritten: only the additive linkage field changes.
fn backfill_brief_created_event_linkage(transaction: &Transaction<'_>) -> Result<()> {
    // Without the historical evidence tables there is nothing to link and no
    // way to classify candidates, so ambiguous-history bookkeeping stays
    // empty instead of misreporting every Brief as uncertain.
    if !table_exists_tx(transaction, "briefs")? || !table_exists_tx(transaction, "audit_events")? {
        return Ok(());
    }
    tracing::info!("materializing brief_created candidates for linkage backfill");
    transaction.execute_batch(
        "DROP TABLE IF EXISTS temp._brief_created_candidate_agg;
         DROP TABLE IF EXISTS temp._brief_created_candidates;
         CREATE TEMP TABLE _brief_created_candidates AS
         SELECT audit_event_id,
                event_seq,
                agent_id AS agent_id_col,
                COALESCE(json_extract(data_json, '$.data.agent_id'), '') AS agent_id_json,
                COALESCE(json_extract(data_json, '$.data.brief_id'), '') AS brief_id
         FROM audit_events
         WHERE kind = 'brief_created';
         CREATE INDEX _idx_brief_created_candidates_lookup
           ON _brief_created_candidates(brief_id, agent_id_col, agent_id_json);
         CREATE TEMP TABLE _brief_created_candidate_agg AS
         SELECT briefs.evidence_id,
                briefs.agent_id,
                briefs.payload_json,
                COUNT(candidates.audit_event_id) AS candidate_count,
                CASE WHEN COUNT(candidates.audit_event_id) = 1
                     THEN MIN(candidates.event_seq)
                     ELSE NULL
                END AS single_event_seq
         FROM briefs
         LEFT JOIN _brief_created_candidates AS candidates
           ON candidates.brief_id = briefs.evidence_id
          AND (candidates.agent_id_col = briefs.agent_id
               OR candidates.agent_id_json = briefs.agent_id)
         WHERE briefs.created_event_seq IS NULL
         GROUP BY briefs.evidence_id, briefs.agent_id, briefs.payload_json;",
    )?;
    let rows: Vec<(String, String, String, i64, Option<i64>)> = {
        let mut statement = transaction.prepare(
            "SELECT evidence_id, agent_id, payload_json, candidate_count, single_event_seq
             FROM _brief_created_candidate_agg",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut linked = 0usize;
    let mut uncertain = 0usize;
    for (evidence_id, agent_id, payload_json, candidate_count, single_event_seq) in rows {
        let reason = if candidate_count == 1 {
            match single_event_seq {
                Some(event_seq) => {
                    let mut brief: holon_domain::BriefRecord = serde_json::from_str(&payload_json)
                        .context("decoding brief payload for created_event_seq backfill")?;
                    // Schema 49's new column is authoritative: when it is NULL, replace any
                    // payload-only value with the uniquely matched audit event sequence.
                    brief.created_event_seq =
                        Some(u64::try_from(event_seq).with_context(|| {
                            format!("brief_created event_seq {event_seq} must be non-negative")
                        })?);
                    transaction.execute(
                        "UPDATE briefs SET created_event_seq = ?1, payload_json = ?2
                         WHERE evidence_id = ?3 AND created_event_seq IS NULL",
                        params![event_seq, serde_json::to_string(&brief)?, evidence_id],
                    )?;
                    linked += 1;
                    continue;
                }
                None => "candidate_event_missing_seq",
            }
        } else if candidate_count == 0 {
            "no_candidate_event"
        } else {
            "ambiguous_candidate_events"
        };
        transaction.execute(
            "INSERT INTO brief_created_linkage_uncertain
               (evidence_id, agent_id, candidate_count, reason, discovered_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(evidence_id) DO UPDATE SET
               candidate_count = excluded.candidate_count,
               reason = excluded.reason,
               discovered_at = excluded.discovered_at",
            params![evidence_id, agent_id, candidate_count, reason, now],
        )?;
        uncertain += 1;
    }
    transaction.execute_batch(
        "DROP TABLE temp._brief_created_candidate_agg;
         DROP TABLE temp._brief_created_candidates;",
    )?;
    if linked > 0 || uncertain > 0 {
        tracing::info!(
            linked,
            uncertain,
            "backfilled brief created_event_seq linkage"
        );
    }
    Ok(())
}

fn backfill_observer_sync_identity_foundations(transaction: &Transaction<'_>) -> Result<()> {
    // Name-accepted upgrade paths can reach this migration without every
    // historical source table present; each source is gated so backfill
    // never fails an otherwise acceptable database.
    if table_exists_tx(transaction, "agent_identities")? {
        // The registry mapping must stay idempotent under downgrade and
        // re-upgrade cycles, so re-runs only add missing rows and converge
        // tombstones instead of rewriting reservation history.
        transaction.execute(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
SELECT agent_id,
       CASE WHEN status IN ('deleted', 'archived') THEN 'retired' ELSE 'active' END,
       created_at,
       CASE WHEN status IN ('deleted', 'archived')
            THEN COALESCE(archived_at, updated_at) ELSE NULL END,
       'agent_registry'
FROM agent_identities
"#,
            [],
        )?;
        transaction.execute(
            r#"
UPDATE agent_identity_reservations
SET reservation_state = 'retired',
    retired_at = COALESCE(
        retired_at,
        (SELECT COALESCE(i.archived_at, i.updated_at)
         FROM agent_identities i
         WHERE i.agent_id = agent_identity_reservations.agent_id)
    )
WHERE reservation_state != 'retired'
  AND agent_id IN (
    SELECT agent_id
    FROM agent_identities
    WHERE status IN ('deleted', 'archived')
  )
"#,
            [],
        )?;
    }
    if table_exists_tx(transaction, "agent_states")? {
        transaction.execute(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
SELECT agent_id, 'retired', updated_at, NULL, 'backfill:agent-state'
FROM agent_states
"#,
            [],
        )?;
    }
    if table_exists_tx(transaction, "agent_deletion_jobs")? {
        transaction.execute(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
SELECT agent_id, 'retired', created_at, completed_at, 'backfill:deletion-evidence'
FROM agent_deletion_jobs
"#,
            [],
        )?;
    }
    if table_exists_tx(transaction, "audit_events")? {
        transaction.execute(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
SELECT agent_id, 'retired', MIN(created_at), NULL, 'backfill:audit'
FROM audit_events
WHERE agent_id IS NOT NULL
GROUP BY agent_id
"#,
            [],
        )?;
    }
    if table_exists_tx(transaction, "agents")? {
        transaction.execute(
            r#"
INSERT OR IGNORE INTO agent_identity_reservations (agent_id, reservation_state, reserved_at, retired_at, source)
SELECT agent_id, 'retired', created_at, NULL, 'backfill:legacy-agents'
FROM agents
"#,
            [],
        )?;
    }

    let mut anomalies = serde_json::Map::new();

    // An agent_states payload that names a different agent than its row key
    // means the historical identity of at least one of the two rows is
    // untrustworthy.
    let mut identity_mismatches = Vec::new();
    if table_exists_tx(transaction, "agent_states")? {
        let mut statement = transaction
            .prepare("SELECT agent_id, payload_json FROM agent_states ORDER BY agent_id ASC")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (row_agent_id, payload_json) = row?;
            let payload_agent_id = serde_json::from_str::<serde_json::Value>(&payload_json)
                .ok()
                .and_then(|payload| {
                    payload
                        .get("agent_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
            if payload_agent_id.as_deref() != Some(row_agent_id.as_str())
                && identity_mismatches.len() < 20
            {
                identity_mismatches.push(row_agent_id);
            }
        }
    }
    if !identity_mismatches.is_empty() {
        anomalies.insert(
            "agent_state_identity_mismatch".to_string(),
            serde_json::json!(identity_mismatches),
        );
    }

    // A completed deletion job whose registry row is still available means
    // the id was reused after retirement before this invariant existed.
    let completed_deletions_with_available_registry: Vec<String> =
        if table_exists_tx(transaction, "agent_deletion_jobs")?
            && table_exists_tx(transaction, "agent_identities")?
        {
            let mut statement = transaction.prepare(
                r#"
SELECT d.agent_id
FROM agent_deletion_jobs d
JOIN agent_identities i ON i.agent_id = d.agent_id
WHERE d.status = 'completed' AND i.status != 'deleted'
ORDER BY d.agent_id ASC
LIMIT 20
"#,
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        } else {
            Vec::new()
        };
    if !completed_deletions_with_available_registry.is_empty() {
        anomalies.insert(
            "completed_deletion_with_available_registry".to_string(),
            serde_json::json!(completed_deletions_with_available_registry),
        );
    }

    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let detail = serde_json::json!({
        "stage": "migration-backfill",
        "anomalies": anomalies,
    })
    .to_string();
    for capability in ["runtime_identity_stable", "agent_identity_reserved"] {
        transaction.execute(
            "INSERT OR REPLACE INTO observer_sync_capability_verifications (capability, verified, verified_at, detail)
             VALUES (?1, 0, ?2, ?3)",
            params![capability, now, detail],
        )?;
    }
    Ok(())
}

fn converge_unresolved_wait_owners(transaction: &Transaction<'_>) -> Result<()> {
    let rows = transaction
        .prepare(
            "SELECT wait_condition_id, agent_id, work_item_id, payload_json
             FROM wait_conditions
             WHERE status IN ('active', 'triggered')
             ORDER BY agent_id ASC,
                      work_item_id IS NOT NULL ASC,
                      work_item_id ASC,
                      updated_at DESC,
                      created_at DESC,
                      wait_condition_id DESC",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let now = Utc::now();
    let mut owners = std::collections::BTreeSet::new();
    for (wait_id, agent_id, work_item_id, payload_json) in rows {
        if owners.insert((agent_id, work_item_id)) {
            continue;
        }
        let mut record: WaitConditionRecord = serde_json::from_str(&payload_json)
            .with_context(|| format!("decoding duplicate unresolved wait {wait_id}"))?;
        record.status = holon_domain::WaitConditionStatus::Cancelled;
        record.updated_at = now;
        record.cancelled_at = Some(now);
        record.resolved_at = None;
        transaction.execute(
            "UPDATE wait_conditions
             SET status = 'cancelled',
                 updated_at = ?1,
                 resolved_at = NULL,
                 cancelled_at = ?1,
                 payload_json = ?2
             WHERE wait_condition_id = ?3",
            params![timestamp(now), serde_json::to_string(&record)?, wait_id,],
        )?;
    }
    Ok(())
}

fn ensure_execution_protocol_authority_columns(connection: &Connection) -> Result<()> {
    if !table_exists_internal(connection, "agent_states")? {
        return Ok(());
    }
    let columns = connection
        .prepare("PRAGMA table_info(agent_states)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !columns.iter().any(|column| column == "control_revision") {
        connection.execute_batch(
            "ALTER TABLE agent_states
               ADD COLUMN control_revision INTEGER NOT NULL DEFAULT 1
               CHECK (control_revision > 0);",
        )?;
    }
    Ok(())
}

fn backfill_execution_protocol_authority(transaction: &Transaction<'_>) -> Result<()> {
    if !table_exists_internal(transaction, "queue_entries")? {
        return Ok(());
    }
    let claims = {
        let mut statement = transaction.prepare(
            "SELECT agent_id, message_id
             FROM queue_entries
             WHERE status = 'dequeued'
             ORDER BY agent_id, message_id",
        )?;
        let agents = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        agents
    };
    let mut imported_agents = std::collections::BTreeSet::new();

    for (agent_id, message_id) in claims {
        let active_admissions = {
            let mut statement = transaction.prepare(
                "SELECT activation_id, owner_kind, owner_id, work_item_id,
                        admitted_generation, payload_json, created_at
                 FROM scheduler_activations
                 WHERE agent_id = ?1
                   AND lifecycle_state IN ('admitted', 'running')
                 ORDER BY activation_id",
            )?;
            let activations = statement
                .query_map([&agent_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            activations
        };
        let mut matching = active_admissions
            .into_iter()
            .map(
                |(
                    activation_id,
                    owner_kind,
                    owner_id,
                    work_item_id,
                    admitted_generation,
                    payload,
                    created_at,
                )| {
                    let admission = serde_json::from_str::<AdmitActivationCommand>(&payload)?;
                    Ok::<_, serde_json::Error>(
                        (admission.activation.provenance.source_id == message_id).then_some((
                            activation_id,
                            owner_kind,
                            owner_id,
                            work_item_id,
                            admitted_generation,
                            admission,
                            created_at,
                        )),
                    )
                },
            )
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("decoding active canonical activation admission")?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        if matching.is_empty() {
            continue;
        }
        if matching.len() != 1 {
            bail!(
                "execution protocol migration found multiple active canonical activations for \
                 dequeued message {agent_id}:{message_id}"
            );
        }
        if !imported_agents.insert(agent_id.clone()) {
            bail!(
                "execution protocol migration found multiple active dequeued claims for agent \
                 {agent_id}"
            );
        }
        let (
            activation_id,
            owner_kind,
            owner_id,
            work_item_id,
            admitted_generation,
            admission,
            admitted_at,
        ) = matching.pop().expect("one matching admission");
        let message = load_migration_message(transaction, &agent_id, &message_id)?;
        let state = execution_protocol_state_from_canonical_claim(
            transaction,
            &agent_id,
            &activation_id,
            &owner_kind,
            &owner_id,
            work_item_id.as_deref(),
            admitted_generation,
            &admission,
            &message,
            admitted_at,
        )?;
        execution_protocol::assert_invariants(&state).map_err(|error| {
            anyhow::anyhow!("invalid migrated execution protocol state: {error}")
        })?;
        crate::execution::persist_migrated_state_tx(transaction, &state)?;
    }
    Ok(())
}

fn load_migration_message(
    transaction: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<MessageEnvelope> {
    let rows = {
        let mut statement = transaction.prepare(
            "SELECT message_seq, payload_json
             FROM messages
             WHERE agent_id = ?1 AND message_id = ?2
             ORDER BY evidence_id",
        )?;
        let rows = statement
            .query_map(params![agent_id, message_id], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    if rows.len() != 1 {
        bail!(
            "execution protocol migration requires exactly one message evidence row for \
             {agent_id}:{message_id}, found {}",
            rows.len()
        );
    }
    let (stored_sequence, payload) = rows.into_iter().next().expect("one message row");
    let stored_sequence = stored_sequence
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "execution protocol migration requires a positive message sequence for \
                 {agent_id}:{message_id}"
            )
        })?;
    let message: MessageEnvelope =
        serde_json::from_str(&payload).context("decoding migration message evidence")?;
    if message.id != message_id
        || message.agent_id != agent_id
        || message.message_seq != Some(stored_sequence)
    {
        bail!(
            "execution protocol migration message evidence identity or sequence mismatch for \
             {agent_id}:{message_id}"
        );
    }
    Ok(message)
}

#[allow(clippy::too_many_arguments)]
fn execution_protocol_state_from_canonical_claim(
    transaction: &Transaction<'_>,
    agent_id: &str,
    activation_id: &str,
    owner_kind: &str,
    owner_id: &str,
    work_item_id: Option<&str>,
    admitted_generation: i64,
    admission: &AdmitActivationCommand,
    message: &MessageEnvelope,
    admitted_at: String,
) -> Result<ExecutionProtocolState> {
    if admission.activation.id != activation_id
        || admission.activation.agent_id != agent_id
        || admission.activation.provenance.source_id != message.id
    {
        bail!("execution protocol migration canonical activation identity mismatch");
    }
    let admitted_generation = u64::try_from(admitted_generation)
        .context("execution protocol migration admitted generation is negative")?;
    if admitted_generation == 0 || admission.expected_scheduling_generation != admitted_generation {
        bail!("execution protocol migration canonical admitted generation is invalid");
    }
    let authority_fences = crate::execution::authority_fences_tx(transaction, agent_id)?;
    let source_revision = message
        .message_seq
        .filter(|revision| *revision > 0)
        .ok_or_else(|| anyhow::anyhow!("execution protocol migration requires message sequence"))?;
    let (source_identity, rejoin, recovery_of_attempt_id) =
        migration_execution_source(transaction, admission, message)?;
    let mut state = ExecutionProtocolState::empty(agent_id);
    let (binding, work_item_source_revision, work_item_generation) = match owner_kind {
        "work_item" if work_item_id == Some(owner_id) => {
            let work_item_id = work_item_id.expect("validated WorkItem owner");
            validate_migration_work_item_binding(admission, work_item_id)?;
            let demand_payload = transaction
                .query_row(
                    "SELECT payload_json
                     FROM scheduler_work_demands
                     WHERE agent_id = ?1 AND work_item_id = ?2",
                    params![agent_id, work_item_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "execution protocol migration WorkItem demand is missing for \
                         {agent_id}:{work_item_id}"
                    )
                })?;
            let demand: WorkDemand = serde_json::from_str(&demand_payload)
                .context("decoding migration WorkItem demand")?;
            if demand.metadata_revision == 0 || demand.scheduling_generation != admitted_generation
            {
                bail!(
                    "execution protocol migration WorkItem demand fence mismatch for \
                     {agent_id}:{work_item_id}"
                );
            }
            state.work_items.insert(
                work_item_id.to_string(),
                WorkItemExecutionRecord {
                    source_revision: demand.metadata_revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: admitted_generation,
                        recovery_ref: None,
                    },
                },
            );
            (
                ExecutionBinding::WorkItem {
                    work_item_id: work_item_id.to_string(),
                },
                Some(demand.metadata_revision),
                Some(admitted_generation),
            )
        }
        "agent_lifecycle" if owner_id == agent_id && work_item_id.is_none() => {
            validate_migration_lifecycle_binding(admission, agent_id)?;
            (
                ExecutionBinding::AgentLifecycle {
                    agent_id: agent_id.to_string(),
                },
                None,
                None,
            )
        }
        _ => bail!(
            "execution protocol migration invalid canonical owner \
             {owner_kind}:{owner_id} for agent {agent_id}"
        ),
    };
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: activation_id.to_string(),
        agent_id: agent_id.to_string(),
        source_message_id: Some(message.id.clone()),
        source: ExecutionSource {
            identity: source_identity,
            generation: source_revision,
        },
        binding,
        provenance: ExecutionProvenance {
            origin: migration_execution_origin(admission.activation.provenance.origin),
            trust: migration_execution_trust(admission.activation.provenance.trust),
            priority: migration_execution_priority(admission.activation.priority),
            correlation_id: message.correlation_id.clone(),
            causation_id: message.causation_id.clone(),
        },
        admitted_fences: AdmittedFences {
            source_revision,
            work_item_source_revision,
            work_item_generation,
            rejoin,
            agent_control_revision: authority_fences.agent_control_revision,
            host_registry_revision: authority_fences.host_registry_revision,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: message.turn_id.clone(),
        recovery_of_attempt_id,
        terminal_outcome_id: None,
        admitted_at,
        terminal_at: None,
    };
    state.attempts.insert(activation_id.to_string(), attempt);
    Ok(state)
}

fn migration_execution_source(
    transaction: &Transaction<'_>,
    admission: &AdmitActivationCommand,
    message: &MessageEnvelope,
) -> Result<(ExecutionSourceIdentity, Option<RejoinFence>, Option<String>)> {
    let result = match &admission.activation.cause {
        ActivationCause::OperatorInput { message_id, .. }
        | ActivationCause::OperatorInterjection { message_id }
        | ActivationCause::MessageIngress { message_id }
        | ActivationCause::LifecycleExternalNudge { message_id }
            if message_id == &message.id =>
        {
            (
                ExecutionSourceIdentity::QueueMessage {
                    message_id: message.id.clone(),
                },
                None,
                None,
            )
        }
        ActivationCause::InternalFollowup { message_id } if message_id == &message.id => (
            ExecutionSourceIdentity::InternalFollowup {
                message_id: message.id.clone(),
            },
            None,
            None,
        ),
        ActivationCause::TaskRejoin {
            task_id,
            message_id,
            ..
        } if message_id == &message.id => {
            let payload = transaction
                .query_row(
                    "SELECT payload_json FROM tasks WHERE task_id = ?1 AND owner_agent_id = ?2",
                    params![task_id, message.agent_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "execution protocol migration task rejoin source is missing: {task_id}"
                    )
                })?;
            let task: TaskRecord =
                serde_json::from_str(&payload).context("decoding migration task rejoin source")?;
            let fence = migration_task_rejoin_fence(&task)?;
            (
                ExecutionSourceIdentity::TaskResult {
                    task_id: task_id.clone(),
                    result_message_id: message.id.clone(),
                },
                Some(fence),
                None,
            )
        }
        ActivationCause::WaitResume {
            wait_id,
            wait_generation: _,
            trigger_id,
            trigger_generation: _,
        } => (
            ExecutionSourceIdentity::TriggeredWait {
                wait_id: wait_id.clone(),
                trigger_message_id: trigger_id.clone(),
                ingress: None,
            },
            None,
            None,
        ),
        ActivationCause::WorkItemRunnable { work_item_id, .. }
        | ActivationCause::WorkItemRecheck { work_item_id, .. } => (
            ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: work_item_id.clone(),
            },
            None,
            None,
        ),
        ActivationCause::SettlementRecovery { activation_id } => (
            ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: migration_binding_work_item_id(&admission.activation.binding)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "execution protocol migration settlement recovery lacks WorkItem"
                        )
                    })?
                    .to_string(),
            },
            None,
            Some(activation_id.clone()),
        ),
        ActivationCause::RuntimeRecovery { .. } => {
            bail!("execution protocol migration cannot losslessly import runtime recovery")
        }
        _ => bail!("execution protocol migration activation cause does not match message evidence"),
    };
    Ok(result)
}

fn migration_binding_work_item_id(binding: &ActivationBinding) -> Option<&str> {
    match binding {
        ActivationBinding::WorkItem { work_item_id }
        | ActivationBinding::WaitOwner {
            owner: SchedulerOwner::WorkItem { work_item_id },
            ..
        } => Some(work_item_id),
        ActivationBinding::Unbound
        | ActivationBinding::WaitOwner { .. }
        | ActivationBinding::Interaction { .. }
        | ActivationBinding::Lifecycle { .. } => None,
    }
}

fn migration_task_rejoin_fence(task: &TaskRecord) -> Result<RejoinFence> {
    let detail = task
        .detail
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("migration task rejoin contract is missing detail"))?;
    let obligation_id = detail
        .get("rejoin_obligation_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| *value == task.id)
        .ok_or_else(|| anyhow::anyhow!("migration task rejoin obligation is invalid"))?;
    let generation = detail
        .get("rejoin_generation")
        .and_then(serde_json::Value::as_u64)
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow::anyhow!("migration task rejoin generation is invalid"))?;
    let parent_turn_id = detail
        .get("parent_turn_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("migration task rejoin parent turn is invalid"))?;
    Ok(RejoinFence {
        obligation_id: obligation_id.to_string(),
        generation,
        source: execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: parent_turn_id.to_string(),
        },
    })
}

fn validate_migration_work_item_binding(
    admission: &AdmitActivationCommand,
    work_item_id: &str,
) -> Result<()> {
    let valid = matches!(
        &admission.activation.binding,
        ActivationBinding::WorkItem {
            work_item_id: bound
        } if bound == work_item_id
    ) || matches!(
        &admission.activation.binding,
        ActivationBinding::WaitOwner {
            owner: SchedulerOwner::WorkItem {
                work_item_id: bound
            },
            ..
        } if bound == work_item_id
    );
    if !valid {
        bail!("execution protocol migration WorkItem binding mismatch");
    }
    Ok(())
}

fn validate_migration_lifecycle_binding(
    admission: &AdmitActivationCommand,
    agent_id: &str,
) -> Result<()> {
    let valid = matches!(
        &admission.activation.binding,
        ActivationBinding::Lifecycle {
            agent_id: bound
        } if bound == agent_id
    ) || matches!(
        &admission.activation.binding,
        ActivationBinding::WaitOwner {
            owner: SchedulerOwner::AgentLifecycle {
                agent_id: bound
            },
            ..
        } if bound == agent_id
    );
    if !valid {
        bail!("execution protocol migration lifecycle binding mismatch");
    }
    Ok(())
}

fn migration_execution_origin(origin: ActivationOrigin) -> ExecutionOrigin {
    match origin {
        ActivationOrigin::Operator => ExecutionOrigin::Operator,
        ActivationOrigin::Channel => ExecutionOrigin::Channel,
        ActivationOrigin::Webhook => ExecutionOrigin::Webhook,
        ActivationOrigin::Callback => ExecutionOrigin::Callback,
        ActivationOrigin::Timer => ExecutionOrigin::Timer,
        ActivationOrigin::System => ExecutionOrigin::System,
        ActivationOrigin::Task => ExecutionOrigin::Task,
        ActivationOrigin::RuntimeRecovery => ExecutionOrigin::RuntimeRecovery,
    }
}

fn migration_execution_trust(trust: ActivationTrust) -> ExecutionTrust {
    match trust {
        ActivationTrust::OperatorInstruction => ExecutionTrust::OperatorInstruction,
        ActivationTrust::RuntimeInstruction => ExecutionTrust::RuntimeInstruction,
        ActivationTrust::IntegrationSignal => ExecutionTrust::IntegrationSignal,
        ActivationTrust::ExternalEvidence => ExecutionTrust::ExternalEvidence,
    }
}

fn migration_execution_priority(priority: ActivationPriority) -> ExecutionPriority {
    match priority {
        ActivationPriority::Background => ExecutionPriority::Background,
        ActivationPriority::Normal => ExecutionPriority::Normal,
        ActivationPriority::Next => ExecutionPriority::Next,
        ActivationPriority::Interject => ExecutionPriority::Interject,
    }
}

fn migrate_runtime_retention_created_at_indexes(connection: &Connection) -> Result<()> {
    if table_exists_internal(connection, "transcript_entries")? {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_transcript_entries_created
               ON transcript_entries(created_at, evidence_id);",
        )?;
    }
    if table_exists_internal(connection, "tool_executions")? {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_tool_executions_created
               ON tool_executions(created_at, evidence_id);",
        )?;
    }
    Ok(())
}

/// Add the keyset indexes the bounded memory index rebuild paginates with.
///
/// Every agent-scoped rebuild source pages one agent's rows by an evidence key
/// while ordering by that same key. Without an `(agent column, key column)`
/// prefix the planner can only filter on the agent column and then sorts each
/// agent's entire backlog through a temporary b-tree *on every page*, so read
/// work grows with the agent's row count instead of the page size. Only
/// append-mostly evidence tables are indexed here; small or hot mutable tables
/// would pay more in write churn than the rebuild saves.
///
/// Tables are guarded because the compatibility chain is applied to synthetic
/// databases that predate them.
fn migrate_memory_rebuild_keyset_indexes(connection: &Connection) -> Result<()> {
    for (table, statement) in [
        (
            "messages",
            "CREATE INDEX IF NOT EXISTS idx_messages_agent_evidence
               ON messages(agent_id, evidence_id);",
        ),
        (
            "tool_executions",
            "CREATE INDEX IF NOT EXISTS idx_tool_executions_agent_evidence
               ON tool_executions(agent_id, evidence_id);",
        ),
        (
            "briefs",
            "CREATE INDEX IF NOT EXISTS idx_briefs_agent_evidence
               ON briefs(agent_id, evidence_id);",
        ),
    ] {
        if table_exists_internal(connection, table)? {
            connection.execute_batch(statement)?;
        }
    }
    Ok(())
}

fn migrate_work_item_agent_updated_index(connection: &Connection) -> Result<()> {
    if table_exists_internal(connection, "work_items")? {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_work_items_agent_updated
             ON work_items(agent_id, updated_at DESC, created_at DESC, work_item_id ASC);",
        )?;
    }
    Ok(())
}

fn migrate_recent_evidence_indexes(connection: &Connection) -> Result<()> {
    if table_exists_internal(connection, "tool_executions")? {
        connection.execute_batch(crate::schema::TOOL_EXECUTIONS_AGENT_LATEST_INDEX)?;
    }
    if table_exists_internal(connection, "delivery_summaries")? {
        connection.execute_batch(crate::schema::DELIVERY_SUMMARIES_AGENT_LATEST_INDEX)?;
    }
    Ok(())
}

fn migrate_briefs_agent_latest_index(connection: &Connection) -> Result<()> {
    if table_exists_internal(connection, "briefs")? {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_briefs_agent_latest
             ON briefs(agent_id, created_at DESC, evidence_id DESC);",
        )?;
    }
    Ok(())
}

fn migrate_recent_transcript_window_index(connection: &Connection) -> Result<()> {
    // Synthetic compatibility databases can omit the evidence tables.
    if table_exists_internal(connection, "transcript_entries")? {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_transcript_entries_recent
             ON transcript_entries(
               agent_id, COALESCE(transcript_seq, 9223372036854775807) DESC,
               created_at DESC, evidence_id ASC
             );",
        )?;
    }
    Ok(())
}

fn drop_work_item_readiness(connection: &Connection) -> Result<()> {
    if !table_exists_internal(connection, "work_items")? {
        return Ok(());
    }
    let columns = connection
        .prepare("PRAGMA table_info(work_items)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if columns.iter().any(|column| column == "readiness") {
        connection.execute_batch("ALTER TABLE work_items DROP COLUMN readiness;")?;
    }
    Ok(())
}

fn repair_runtime_sequence_duplicates(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "DROP INDEX IF EXISTS idx_audit_events_agent_event_seq_unique;
         DROP INDEX IF EXISTS idx_audit_events_host_event_seq_unique;
         DROP INDEX IF EXISTS idx_messages_agent_message_seq_unique;
         DROP INDEX IF EXISTS idx_transcript_entries_agent_transcript_seq_unique;",
    )?;
    if table_exists_internal(connection, "audit_events")? {
        let audit_resequenced = resequence_duplicate_scopes(
            connection,
            "audit_events",
            "CASE WHEN agent_id IS NULL THEN 'host' ELSE 'agent:' || agent_id END",
            "event_seq",
            "audit_event_id",
            "data_json",
            false,
        )?;
        if audit_resequenced {
            rotate_audit_event_epoch(connection)?;
        }
    }
    if table_exists_internal(connection, "messages")? {
        resequence_duplicate_scopes(
            connection,
            "messages",
            "'agent:' || agent_id",
            "message_seq",
            "evidence_id",
            "payload_json",
            true,
        )?;
    }
    if table_exists_internal(connection, "transcript_entries")? {
        resequence_duplicate_scopes(
            connection,
            "transcript_entries",
            "'agent:' || agent_id",
            "transcript_seq",
            "evidence_id",
            "payload_json",
            true,
        )?;
    }
    Ok(())
}

fn migrate_runtime_sequences(connection: &Connection) -> Result<()> {
    if table_exists_internal(connection, "audit_events")? {
        connection.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_audit_events_agent_event_seq_unique
               ON audit_events(agent_id, event_seq)
               WHERE agent_id IS NOT NULL AND event_seq IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS idx_audit_events_host_event_seq_unique
               ON audit_events(event_seq)
               WHERE agent_id IS NULL AND event_seq IS NOT NULL;
             INSERT INTO runtime_sequences(domain, scope_key, last_value)
             SELECT
               'audit_event',
               CASE WHEN agent_id IS NULL THEN 'host' ELSE 'agent:' || agent_id END,
               MAX(event_seq)
             FROM audit_events
             WHERE event_seq IS NOT NULL
             GROUP BY agent_id
             ON CONFLICT(domain, scope_key) DO UPDATE SET
               last_value = MAX(runtime_sequences.last_value, excluded.last_value);",
        )?;
    }
    if table_exists_internal(connection, "messages")? {
        connection.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_agent_message_seq_unique
               ON messages(agent_id, message_seq)
               WHERE message_seq IS NOT NULL;
             INSERT INTO runtime_sequences(domain, scope_key, last_value)
             SELECT 'message', 'agent:' || agent_id, MAX(message_seq)
             FROM messages
             WHERE message_seq IS NOT NULL
             GROUP BY agent_id
             ON CONFLICT(domain, scope_key) DO UPDATE SET
               last_value = MAX(runtime_sequences.last_value, excluded.last_value);",
        )?;
    }
    if table_exists_internal(connection, "transcript_entries")? {
        connection.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_transcript_entries_agent_transcript_seq_unique
               ON transcript_entries(agent_id, transcript_seq)
               WHERE transcript_seq IS NOT NULL;
             INSERT INTO runtime_sequences(domain, scope_key, last_value)
             SELECT 'transcript', 'agent:' || agent_id, MAX(transcript_seq)
             FROM transcript_entries
             WHERE transcript_seq IS NOT NULL
             GROUP BY agent_id
             ON CONFLICT(domain, scope_key) DO UPDATE SET
               last_value = MAX(runtime_sequences.last_value, excluded.last_value);",
        )?;
    }
    Ok(())
}

fn table_exists_internal(connection: &Connection, table_name: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(
               SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1
             )",
            [table_name],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

fn resequence_duplicate_scopes(
    connection: &Connection,
    table: &str,
    scope_expression: &str,
    sequence_column: &str,
    id_column: &str,
    payload_column: &str,
    update_content_hash: bool,
) -> Result<bool> {
    let sql = format!(
        "WITH scoped AS (
           SELECT
             {id_column} AS record_id,
             {scope_expression} AS scope_key,
             {sequence_column} AS sequence,
             created_at,
             {payload_column} AS payload_json
           FROM {table}
           WHERE {sequence_column} IS NOT NULL
         ),
         duplicate_scopes AS (
           SELECT DISTINCT scope_key
           FROM scoped
           GROUP BY scope_key, sequence
           HAVING COUNT(*) > 1
         ),
         ranked AS (
           SELECT
             record_id,
             scope_key,
             sequence,
             payload_json,
             ROW_NUMBER() OVER (
               PARTITION BY scope_key
               ORDER BY sequence, created_at, record_id
             ) AS new_sequence
           FROM scoped
           WHERE scope_key IN (SELECT scope_key FROM duplicate_scopes)
         )
         SELECT record_id, scope_key, sequence, new_sequence, payload_json
         FROM ranked
         ORDER BY scope_key, new_sequence"
    );
    let resequenced = connection
        .prepare(&sql)?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let changed = !resequenced.is_empty();
    for (record_id, scope_key, old_sequence, new_sequence, payload_json) in resequenced {
        let mut payload: serde_json::Value = serde_json::from_str(&payload_json).with_context(|| {
            format!(
                "decoding runtime sequence payload during migration: table={table}, record_id={record_id}"
            )
        })?;
        let object = payload.as_object_mut().with_context(|| {
            format!(
                "runtime sequence payload is not an object: table={table}, record_id={record_id}"
            )
        })?;
        object.insert(
            sequence_column.to_string(),
            serde_json::Value::from(new_sequence),
        );
        let payload_json = serde_json::to_string(&payload)?;
        let updated = if update_content_hash {
            let sql = format!(
                "UPDATE {table}
                 SET {sequence_column} = ?1, {payload_column} = ?2, content_hash = ?3
                 WHERE {id_column} = ?4 AND {sequence_column} = ?5"
            );
            connection.execute(
                &sql,
                params![
                    new_sequence,
                    payload_json,
                    content_hash(&payload_json),
                    record_id,
                    old_sequence
                ],
            )?
        } else {
            let sql = format!(
                "UPDATE {table}
                 SET {sequence_column} = ?1, {payload_column} = ?2
                 WHERE {id_column} = ?3 AND {sequence_column} = ?4"
            );
            connection.execute(
                &sql,
                params![new_sequence, payload_json, record_id, old_sequence],
            )?
        };
        anyhow::ensure!(
            updated == 1,
            "runtime sequence migration failed to repair duplicate: table={table}, scope={scope_key}, record_id={record_id}"
        );
    }
    Ok(changed)
}

fn rotate_audit_event_epoch(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS runtime_metadata (
           key TEXT PRIMARY KEY,
           value TEXT NOT NULL,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL
         );",
    )?;
    let epoch = holon_domain::ids::event_log_epoch_id();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    connection.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('event_log_epoch', ?1, ?2, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![epoch, now],
    )?;

    let events = connection
        .prepare("SELECT audit_event_id, data_json FROM audit_events")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (record_id, payload_json) in events {
        let mut payload: serde_json::Value =
            serde_json::from_str(&payload_json).with_context(|| {
                format!(
                    "decoding audit event payload while rotating event-log epoch: record_id={record_id}"
                )
            })?;
        let object = payload.as_object_mut().with_context(|| {
            format!(
                "audit event payload is not an object while rotating event-log epoch: record_id={record_id}"
            )
        })?;
        object.insert(
            "event_log_epoch".to_string(),
            serde_json::Value::String(epoch.clone()),
        );
        connection.execute(
            "UPDATE audit_events SET data_json = ?1 WHERE audit_event_id = ?2",
            params![serde_json::to_string(&payload)?, record_id],
        )?;
    }
    Ok(())
}

/// Backfill `wake_sources_json` and `continuation_json` from `payload_json`
/// for existing rows that still have the default values.
pub fn backfill_wait_condition_payload_columns(connection: &Connection) -> Result<()> {
    // Check if wait_conditions table exists (may not exist in test databases)
    let table_exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'wait_conditions')",
        [],
        |row| row.get(0),
    )?;
    if !table_exists {
        return Ok(());
    }

    // Check if columns exist, add them if they don't
    let columns: Vec<String> = connection
        .prepare("PRAGMA table_info(wait_conditions)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    if !columns.iter().any(|c| c == "wake_sources_json") {
        connection.execute_batch(
            "ALTER TABLE wait_conditions ADD COLUMN wake_sources_json TEXT NOT NULL DEFAULT '[]'",
        )?;
    }
    if !columns.iter().any(|c| c == "continuation_json") {
        connection
            .execute_batch("ALTER TABLE wait_conditions ADD COLUMN continuation_json TEXT")?;
    }

    let needs_backfill: i64 = connection.query_row(
        "SELECT COUNT(*) FROM wait_conditions WHERE wake_sources_json = '[]' AND continuation_json IS NULL",
        [],
        |row| row.get(0),
    )?;
    if needs_backfill == 0 {
        return Ok(());
    }
    let mut stmt = connection.prepare(
        "SELECT wait_condition_id, payload_json FROM wait_conditions WHERE wake_sources_json = '[]' AND continuation_json IS NULL",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut updates = 0usize;
    for (id, payload) in rows {
        let record: WaitConditionRecord = serde_json::from_str(&payload)
            .context("decoding wait condition payload for backfill")?;
        let wake_sources_json = serde_json::to_string(&record.wake_sources)?;
        let continuation_json = record
            .continuation
            .as_ref()
            .map(|v| serde_json::to_string(v))
            .transpose()?;
        connection.execute(
            "UPDATE wait_conditions SET wake_sources_json = ?1, continuation_json = ?2 WHERE wait_condition_id = ?3",
            params![wake_sources_json, continuation_json, id],
        )?;
        updates += 1;
    }
    tracing::info!(
        updates,
        "backfilled wait_conditions wake_sources_json/continuation_json"
    );
    Ok(())
}

/// v125-only normalization for historical Work whose canonical ownership is
/// proven. Fixed checkpoints and the retired shadow rows stay frozen.
pub fn backfill_work_item_blocker_wait_provenance_tx(transaction: &Transaction<'_>) -> Result<()> {
    let rows: Vec<(String, String, String)> = transaction
        .prepare(
            "SELECT work_item_id, agent_id, payload_json FROM work_items
             WHERE blocked_by IS NOT NULL
               AND identity_incarnation IS NOT NULL",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (work_item_id, agent_id, payload) in rows {
        let mut record: WorkItemRecord = serde_json::from_str(&payload)
            .context("decoding work item payload for blocker provenance backfill")?;
        let Some(blocked_by) = record.blocked_by.as_deref() else {
            continue;
        };
        if record.blocked_by_wait_id.is_some() {
            continue;
        }
        let Some(owner_wait_id) =
            historical_blocker_wait_id_tx(transaction, &agent_id, &work_item_id, blocked_by)?
        else {
            continue;
        };
        record.blocked_by_wait_id = Some(owner_wait_id);
        transaction.execute(
            "UPDATE work_items SET payload_json = ?1 WHERE work_item_id = ?2",
            params![serde_json::to_string(&record)?, work_item_id],
        )?;
    }
    Ok(())
}

/// Returns the unambiguous most recently updated Wait for this legacy blocker.
pub fn historical_blocker_wait_id_tx(
    transaction: &Transaction<'_>,
    agent_id: &str,
    work_item_id: &str,
    blocked_by: &str,
) -> Result<Option<String>> {
    let mut statement = transaction.prepare(
        "SELECT wait_condition_id, updated_at FROM wait_conditions
         WHERE agent_id=?1 AND work_item_id=?2 AND waiting_for=?3
         ORDER BY updated_at DESC, wait_condition_id LIMIT 2",
    )?;
    let mut rows = statement.query(params![agent_id, work_item_id, blocked_by])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let id: String = row.get(0)?;
    let updated_at: String = row.get(1)?;
    if let Some(other) = rows.next()? {
        if other.get::<_, String>(1)? == updated_at {
            return Ok(None);
        }
    }
    Ok(Some(id))
}

pub fn backfill_work_item_recheck_columns(connection: &Connection) -> Result<()> {
    // Check if work_items table exists (may not exist in test databases)
    let table_exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'work_items')",
        [],
        |row| row.get(0),
    )?;
    if !table_exists {
        return Ok(());
    }

    let columns: Vec<String> = connection
        .prepare("PRAGMA table_info(work_items)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut added = false;
    if !columns.iter().any(|c| c == "blocked_by") {
        connection.execute_batch("ALTER TABLE work_items ADD COLUMN blocked_by TEXT")?;
        added = true;
    }
    if !columns.iter().any(|c| c == "recheck_at") {
        connection.execute_batch("ALTER TABLE work_items ADD COLUMN recheck_at TEXT")?;
        added = true;
    }
    if !columns.iter().any(|c| c == "recheck_consumed_at") {
        connection.execute_batch("ALTER TABLE work_items ADD COLUMN recheck_consumed_at TEXT")?;
        added = true;
    }
    if added {
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_work_items_recheck \
             ON work_items(agent_id, state, blocked_by, recheck_at)",
        )?;
    }

    let needs_backfill: i64 = connection.query_row(
        "SELECT COUNT(*) FROM work_items WHERE blocked_by IS NULL AND recheck_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    if needs_backfill == 0 {
        return Ok(());
    }
    let mut stmt = connection.prepare(
        "SELECT work_item_id, payload_json FROM work_items WHERE blocked_by IS NULL AND recheck_at IS NULL",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut updates = 0usize;
    for (id, payload) in rows {
        let record: WorkItemRecord = serde_json::from_str(&payload)
            .context("decoding work item payload for recheck column backfill")?;
        let blocked_by = record.blocked_by.clone();
        let recheck_at = record.recheck_at.map(|t| timestamp(t));
        let recheck_consumed_at = record.recheck_consumed_at.map(|t| timestamp(t));
        // Only update if there is actually a value to set
        if blocked_by.is_some() || recheck_at.is_some() || recheck_consumed_at.is_some() {
            connection.execute(
                "UPDATE work_items SET blocked_by = ?1, recheck_at = ?2, recheck_consumed_at = ?3 \
                 WHERE work_item_id = ?4",
                params![blocked_by, recheck_at, recheck_consumed_at, id],
            )?;
            updates += 1;
        }
    }
    if updates > 0 {
        tracing::info!(
            updates,
            "backfilled work_items blocked_by/recheck_at/recheck_consumed_at"
        );
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub fn table_exists(connection: &Connection, table_name: &str) -> Result<bool> {
    let exists = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table_name],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(exists)
}

pub fn current_schema_version(connection: &Connection) -> Result<i64> {
    ensure_migration_table(connection)?;
    let version = connection.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    Ok(version)
}

pub fn max_known_migration_version() -> i64 {
    MIGRATIONS
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap_or(0)
}

pub fn timestamp(value: chrono::DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Observation-only count of migrations applied during a `migrate` run,
/// derived from the migrator's existing ledger checks without extra queries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MigrationRunSummary {
    pub applied: u64,
}

/// Apply the published schema and reconcile known feature migration histories.
pub fn migrate(
    connection: &mut Connection,
    runtime_backfill: impl FnMut(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
) -> Result<()> {
    migrate_observed(connection, runtime_backfill).map(|_| ())
}

/// Apply the published schema and return the number of migrations actually
/// applied (including those covered by the release baseline path).
pub fn migrate_observed(
    connection: &mut Connection,
    mut runtime_backfill: impl FnMut(&Transaction<'_>, RuntimeBackfill<'_>) -> Result<()>,
) -> Result<MigrationRunSummary> {
    let plan = inspect_upgrade(connection)?;
    let max_known_version = max_known_migration_version();
    if plan.current > max_known_version {
        return Ok(MigrationRunSummary::default());
    }
    ensure_migration_table(connection)?;
    history::reconcile_feature_history(connection)?;
    let current_version = current_schema_version(connection)?;
    let mut applied = 0u64;
    if current_version <= PUBLISHED_MIGRATION_FLOOR && max_known_version >= RELEASE_BASELINE_TARGET
    {
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| migration.version <= PUBLISHED_MIGRATION_FLOOR)
        {
            if apply_migration_observed(connection, migration, &mut runtime_backfill)? {
                applied += 1;
            }
        }
        apply_release_baseline(connection)?;
        applied += MIGRATIONS
            .iter()
            .filter(|migration| {
                migration.version > PUBLISHED_MIGRATION_FLOOR
                    && migration.version <= RELEASE_BASELINE_TARGET
            })
            .count() as u64;
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| migration.version > RELEASE_BASELINE_TARGET)
        {
            if apply_migration_observed(connection, migration, &mut runtime_backfill)? {
                applied += 1;
            }
        }
    } else {
        for migration in MIGRATIONS {
            if apply_migration_observed(connection, migration, &mut runtime_backfill)? {
                applied += 1;
            }
        }
    }
    if current_schema_version(connection)? >= STORAGE_DOMAINS_RETIREMENT_VERSION
        && table_exists_tx_on_connection(connection, "storage_domains")?
    {
        bail!(
            "runtime db schema drift: schema_migrations reports >= v{STORAGE_DOMAINS_RETIREMENT_VERSION}, \
             but retired storage_domains table is still present"
        );
    }
    Ok(MigrationRunSummary { applied })
}

fn table_exists_tx_on_connection(connection: &Connection, table: &str) -> Result<bool> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?;
    Ok(exists)
}

#[cfg(test)]
mod runtime_backfill_tests;

#[cfg(test)]
mod private_identity_partition_tests;
#[cfg(test)]
mod retired_destructive_operation_tests;
#[cfg(test)]
mod retired_outcome_migration_tests;
#[cfg(test)]
mod retired_receipt_cleanup_tests;
#[cfg(test)]
mod retired_work_item_in_flight_tests;
