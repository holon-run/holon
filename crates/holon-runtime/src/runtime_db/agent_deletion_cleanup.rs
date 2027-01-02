//! Fenced deletion only: settle execution first, then erase private projections.
//!
//! Ownership is explicit rather than inferred from timestamps or turn incarnation.
//! Identity reservations and content-free canonical lineage/supervision facts survive.

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::{
    evidence::upsert_agent_state_tx,
    legacy_scheduler_wire::{ActivationLifecycleState, AdmitActivationCommand},
    repositories::{
        decode_execution_root_entry_payload, upsert_queue_entry_tx, upsert_turn_record_tx,
        upsert_wait_condition_tx,
    },
    task_result_settlement::{settle_activation_tx, TaskResultSettlementDisposition},
    transitions::execution_protocol_repository::retire_agent_execution_tx,
    RuntimeDb,
};
use crate::types::deletion_failure::mark_ownership_unresolved;
use crate::types::{
    AgentDeletionJob, AgentDeletionPhase, AgentDeletionStatus, AgentIdentityRecord,
    AgentRegistryStatus, AgentState, AgentStatus, ExecutionRootEntry, QueueEntryRecord,
    QueueEntryStatus, TurnNoBriefReason, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
    WaitConditionRecord, WaitConditionStatus,
};

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "agent_deletion_cleanup/supervised_admission_tests.rs"]
mod supervised_admission_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "agent_deletion_cleanup/export_and_ownership_tests.rs"]
mod export_and_ownership_tests;

#[path = "agent_deletion_cleanup/readonly_stop.rs"]
mod readonly_stop;

const REASON: &str = "agent_deleted";

// Exact sqlite_master SQL for the branch's fixed Scheduling/Task DELETE guards.
// All retired shadow fixed-inventory tables were physically dropped in v133;
// `checked_fixed_delete_guards_tx` continues verifying no unexpected DELETE
// trigger reappears on `scheduling_*` or `task_*`.
const FIXED_DELETE_GUARDS: &[(&str, &str, &str)] = &[];

use holon_storage::private_tables::PRIVATE_TABLES;

// Resolve ownerless projections through source rows, never their payload.
// Export and purge must use exactly the same selectors.
const DEPENDENT_TABLES: &[(&str, &str)] = &[
    (
        "memory_documents_fts",
        "document_key IN (SELECT document_key FROM memory_documents WHERE agent_id = ?1)",
    ),
    (
        "memory_documents_fts_rows",
        "document_key IN (SELECT document_key FROM memory_documents WHERE agent_id = ?1)",
    ),
    (
        "timer_wakes",
        "timer_id IN (SELECT timer_id FROM timers WHERE agent_id = ?1)",
    ),
    (
        "subagent_cleanup_failure_notices",
        "brief_id IN (SELECT evidence_id FROM briefs WHERE agent_id = ?1)",
    ),
    // Parent-owned reminders are not the child's private history.
    ("subagent_cleanup_outbox", "parent_agent_id = ?1"),
    ("subagent_cleanup_observations", "parent_agent_id = ?1"),
    ("workspace_occupancies", "holder_agent_id = ?1"),
    (
        "scheduler_protocol_command_conflict_attempts",
        "partition_kind = 'agent' AND partition_key = ?1",
    ),
];

const SEED_OWNER: &str =
    "seed_id IN (SELECT seed_id FROM episode_continuity_seeds WHERE agent_id = ?1)";
#[cfg(test)]
use holon_storage::schema::RECEIPT_SCOPE_INDEX_SCHEMA;
use holon_storage::single_receipt_scope_agent;

macro_rules! receipt_member {
    () => {
        receipt_member!("scopes_json")
    };
    ($column:literal) => {
        concat!(
            "((",
            single_receipt_scope_agent!($column),
            ") = ?1 OR ((",
            single_receipt_scope_agent!($column),
            ") IS NULL AND EXISTS(SELECT 1 FROM json_each(",
            $column,
            ") s
                WHERE json_extract(s.value,'$.agent_id') = ?1)))"
        )
    };
}

const RECEIPT_MEMBER: &str = receipt_member!();
// Exact readonly Stop groups are validated by assert_command_ownership_tx in
// the same transaction. Their whole receipt stays with the parent writer.
// Likewise, accepted two-scope message-wait Queue receipts stay with their
// target receiver (`delivery_receipt.target_agent_id`) so caller-first deletion
// preserves the live target's immutable delivery receipt (#6026).
const RECEIPT_OWNER: &str = concat!(
    receipt_member!(),
    " AND NOT COALESCE(json_extract(outcome_json,'$.result.kind')='task'
      AND json_type(outcome_json,'$.result.stop')='object'
      AND json_extract(outcome_json,'$.result.stop.scope.agent_id') != ?1,0)",
    " AND NOT COALESCE(json_extract(outcome_json,'$.result.kind')='transition'
      AND json_type(outcome_json,'$.delivery_receipt')='object'
      AND json_extract(outcome_json,'$.delivery_receipt.target_agent_id') != ?1,0)"
);

const ORPHAN_PROVIDER_RECOVERY_REQUESTS: &str = "episode_key IN (
    SELECT episode_key FROM provider_recovery_episodes
    WHERE CASE WHEN json_valid(binding_json) THEN json_extract(binding_json,'$.agent_id') = ?1 ELSE 0 END
  ) OR (
    NOT EXISTS (
      SELECT 1 FROM provider_recovery_episodes e
      WHERE e.episode_key = provider_recovery_requests.episode_key
    )
    AND CASE
      WHEN json_valid(scopes_json) THEN EXISTS (
        SELECT 1 FROM json_each(scopes_json) s
        WHERE json_extract(s.value,'$.scope.agent_id') = ?1
           OR json_extract(s.value,'$.agent_id') = ?1
      )
      ELSE 0
    END
  )";

// Private dependent projections, child-before-source for both archive/purge.
// Original seed ownership, not today's binding, owns legacy/unbound captures.
const DOMAIN_DEPENDENT_TABLES: &[(&str, &str)] = &[
    ("runtime_sequences", holon_storage::private_tables::PRIVATE_BIRTH_SCOPE),
    ("episode_continuity_members", SEED_OWNER),
    ("episode_continuity_imports", SEED_OWNER),
    (
        "task_result_recovery_admissions",
        "result_identity IN (SELECT result_identity FROM task_result_settlements WHERE agent_id = ?1)",
    ),
    (
        "provider_recovery_requests",
        ORPHAN_PROVIDER_RECOVERY_REQUESTS,
    ),
    (
        "provider_recovery_episodes",
        "CASE WHEN json_valid(binding_json) THEN json_extract(binding_json,'$.agent_id') = ?1 ELSE 0 END",
    ),
];

// Effects reference original receipts, so these sources are deleted last.
const COMMAND_DEPENDENT_TABLES: &[(&str, &str)] = &[
    (
        "dispatch_memory_auto_commands",
        concat!(
            "command_nonce IN (SELECT command_nonce FROM input_mutation_receipts WHERE ",
            receipt_member!(),
            ")"
        ),
    ),
    ("input_mutation_receipts", RECEIPT_OWNER),
];

// Internal records and derived projections are purged at Index, not exported.
// Children precede their sources, including queue_entries and repair blocks.
pub(super) const PURGE_ONLY_TABLES: &[(&str, &str)] = &[
    (
        "source_revision_repair_block_sources",
        "agent_id = ?1 OR episode_id IN (SELECT episode_id FROM source_revision_repair_blocks WHERE agent_id = ?1)",
    ),
    ("provider_recovery_budget_baselines", "agent_id = ?1"),
    ("provider_recovery_successors", "agent_id = ?1"),
    ("queue_dispatch_order", "agent_id = ?1"),
    ("queue_injection_requests", "agent_id = ?1"),
    ("queue_message_dispositions", "agent_id = ?1"),
];

pub(super) const FINALIZE_ARTIFACT_TABLE: &str = "pending_artifact_deletions";
pub(crate) const PURGE_DELETE_BATCH_ROWS: usize = 500;

#[derive(Debug, Deserialize, Serialize)]
struct CleanupProof {
    incarnation: u64,
    settled: bool,
    purged: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    purge_started: bool,
}

/// The host must fence admission and unload execution before calling this.
pub(crate) fn settle_execution(
    db: &RuntimeDb,
    agent_id: &str,
    expected_incarnation: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    db.transaction(|tx| {
        fenced_identity_tx(tx, agent_id, expected_incarnation)?;
        if proof_tx(tx, agent_id)?
            .is_some_and(|proof| proof.incarnation == expected_incarnation && proof.purged)
        {
            let _ =
                super::agent_deletion_repair::rehome_proven_post_purge_target_audits_for_agent_tx(
                    tx, agent_id,
                )?;
            return assert_private_history_cleared_tx(tx, agent_id);
        }
        for mut wait in payloads::<WaitConditionRecord>(tx, "wait_conditions", agent_id)? {
            ensure!(wait.agent_id == agent_id, "wait ownership index mismatch");
            if matches!(
                wait.status,
                WaitConditionStatus::Active | WaitConditionStatus::Triggered
            ) {
                wait.status = WaitConditionStatus::Cancelled;
                wait.updated_at = now;
                wait.cancelled_at = Some(now);
                upsert_wait_condition_tx(tx, &wait)?;
            }
        }
        retire_agent_execution_tx(tx, agent_id)?;
        for mut command in
            payloads::<AdmitActivationCommand>(tx, "scheduler_activations", agent_id)?
        {
            let activation = &mut command.activation;
            ensure!(
                activation.agent_id == agent_id,
                "activation ownership index mismatch"
            );
            if matches!(
                activation.state,
                ActivationLifecycleState::Admitted
                    | ActivationLifecycleState::Running
                    | ActivationLifecycleState::SettlementMissing
            ) {
                // Only the compatibility wire type survives the scheduler retirement.
                activation.state = ActivationLifecycleState::Cancelled;
                let activation_id = activation.id.clone();
                tx.execute(
                    "UPDATE scheduler_activations SET lifecycle_state = 'cancelled',
                     payload_json = ?3, updated_at = ?4 WHERE agent_id = ?1 AND activation_id = ?2",
                    params![
                        agent_id,
                        activation_id,
                        serde_json::to_string(&command)?,
                        now.to_rfc3339()
                    ],
                )?;
            }
        }

        for mut turn in payloads::<TurnRecord>(tx, "turn_records", agent_id)? {
            ensure!(turn.agent_id == agent_id, "turn ownership index mismatch");
            if turn.terminal.is_some() {
                continue;
            }
            let has_brief: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM briefs WHERE agent_id = ?1 AND turn_id = ?2)",
                params![agent_id, turn.turn_id],
                |row| row.get(0),
            )?;
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Interrupted,
                reason: Some(REASON.into()),
                no_brief_reason: (!has_brief).then_some(TurnNoBriefReason::Interrupted),
                completed_at: now,
                duration_ms: 0,
            });
            upsert_turn_record_tx(tx, &turn)?;
        }
        for mut queue in payloads::<QueueEntryRecord>(tx, "queue_entries", agent_id)? {
            ensure!(queue.agent_id == agent_id, "queue ownership index mismatch");
            if matches!(
                queue.status,
                QueueEntryStatus::Queued
                    | QueueEntryStatus::Interrupted
                    | QueueEntryStatus::Dequeued
            ) {
                queue.status = QueueEntryStatus::Aborted;
                queue.updated_at = now;
                upsert_queue_entry_tx(tx, &queue)?;
            }
        }
        // Every other deletion prerequisite has already been cleared by the
        // caller before this final cleanup runs. Rows parked by a local
        // provider dispatch rejection name an unrecoverable replay source and
        // are finalized idempotently here with an independent audit. Every
        // other unsettled row keeps the normal owner-closed cleanup below; the
        // global `pending_result_settlement` blocker stays unchanged.
        let activations = {
            let mut statement = tx.prepare(
                "SELECT DISTINCT activation_id FROM task_result_settlements
                 WHERE agent_id = ?1 AND state = 'caller_admitted'",
            )?;
            let activations = statement
                .query_map([agent_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            activations
        };
        for activation in activations {
            let identities = {
                let mut statement = tx.prepare(
                    "SELECT result_identity FROM task_result_settlements
                     WHERE agent_id = ?1 AND activation_id = ?2
                       AND state = 'caller_admitted'",
                )?;
                let rows = statement
                    .query_map(params![agent_id, activation], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            let mut unreconciled = false;
            let mut retained_provider_dispatch = None;
            for identity in identities {
                if crate::runtime_db::task_result_settlement::
                    reconcile_provider_dispatch_rejected_tx(
                        tx,
                        agent_id,
                        &identity,
                        "delete_agent_cleanup",
                        now,
                    )?
                {
                    continue;
                }
                let provider_dispatch_paused = crate::runtime_db::task_result_settlement::
                    is_paused_provider_dispatch_rejected_by_identity_tx(tx, agent_id, &identity)?;
                if provider_dispatch_paused {
                    // Strict reconciliation deliberately retains incomplete
                    // evidence. Never disguise that blocker as OwnerClosed.
                    retained_provider_dispatch
                        .get_or_insert((identity.clone(), activation.clone()));
                    continue;
                }
                unreconciled = true;
            }
            if let Some((result_identity, activation_id)) = retained_provider_dispatch {
                return Err(mark_ownership_unresolved(anyhow::anyhow!(
                    "provider-dispatch recovery evidence incomplete for agent {agent_id}, \
                     result_identity {result_identity}, activation_id {activation_id}"
                )));
            }
            if unreconciled {
                settle_activation_tx(
                    tx,
                    agent_id,
                    &activation,
                    TaskResultSettlementDisposition::OwnerClosed,
                    now,
                )?;
            }
        }
        for mut state in payloads::<AgentState>(tx, "agent_states", agent_id)? {
            ensure!(state.id == agent_id, "runtime state ownership mismatch");
            if state.current_run_id.is_some()
                || state.current_turn_id.is_some()
                || state.current_execution_binding.is_some()
                || state.sleeping_until.is_some()
                || state.pending_wake_hint.is_some()
                || state.inbox_wake.is_some()
            {
                state.current_run_id = None;
                state.current_turn_id = None;
                state.current_turn_work_item_id = None;
                state.current_execution_binding = None;
                state.current_turn_operator_binding_id = None;
                state.current_turn_operator_reply_route_id = None;
                state.sleeping_until = None;
                state.pending_wake_hint = None;
                state.inbox_wake = None;
                state.status = AgentStatus::Stopped;
                upsert_agent_state_tx(tx, &state)?;
            }
        }
        assert_execution_settled_tx(tx, agent_id)?;
        write_proof_tx(tx, agent_id, expected_incarnation, false, now)
    })
}

/// Whether the irreversible cleanup boundary (the Index phase purge) has been
/// reached for this agent's current incarnation.
///
/// The Fence/Quiesce settlement proof alone is reversible: no private row has
/// been destroyed yet. Once the Index purge has started (`purge_started`) or
/// finished (`purged`), the identity can no longer be returned to `Active`
/// without fabricating an `Active` identity whose private history is gone
/// (#5636). Callers that want to "abandon" must consult this first.
pub(crate) fn private_history_cleanup_started_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<bool> {
    Ok(match proof_tx(tx, agent_id)? {
        Some(proof) => proof.purge_started || proof.purged,
        None => false,
    })
}

/// Erase only proven private rows in bounded writer batches. Live resources must
/// already be cancelled.
pub(crate) fn purge_private_history(
    db: &RuntimeDb,
    agent_id: &str,
    expected_incarnation: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    purge_private_history_with_batch_rows(
        db,
        agent_id,
        expected_incarnation,
        now,
        PURGE_DELETE_BATCH_ROWS,
    )
}

pub(crate) fn purge_private_history_with_batch_rows(
    db: &RuntimeDb,
    agent_id: &str,
    expected_incarnation: u64,
    now: DateTime<Utc>,
    batch_rows: usize,
) -> Result<()> {
    ensure!(batch_rows > 0, "purge delete batch rows must be positive");
    let mut table_cursor = 0usize;
    loop {
        let context = super::write_queue::RuntimeDbWriteContext::sync(
            "runtime_db.agent_deletion.purge_batch",
            "private_history",
        )
        .with_agent_id(agent_id);
        let (done, next_cursor) = db.transaction_with_context(context, |tx| {
            fenced_identity_tx(tx, agent_id, expected_incarnation)?;
            let proof =
                proof_tx(tx, agent_id)?.context("deletion execution has not been settled")?;
            ensure!(
                proof.incarnation == expected_incarnation && proof.settled,
                "deletion execution settlement proof does not match incarnation"
            );
            assert_execution_settled_tx(tx, agent_id)?;
            assert_no_live_resources_tx(tx, agent_id)?;
            force_detach_shared_blocking_records_tx(tx, agent_id)?;
            if proof.purge_started && !proof.purged {
                assert_safe_ownership_without_commands_tx(tx, agent_id)?;
            } else {
                assert_safe_ownership_tx(tx, agent_id)?;
            }
            assert_payload_ownership_tx(tx, agent_id)?;
            assert_search_schema_tx(tx)?;

            let guards = checked_fixed_delete_guards_tx(tx)?;
            for (name, _) in &guards {
                tx.execute_batch(&format!("DROP TRIGGER {}", quoted(name)))?;
            }
            let mut selections = Vec::new();
            for &(table, predicate) in PURGE_ONLY_TABLES {
                if table_exists(tx, table)? {
                    selections.push((table, predicate.to_owned()));
                }
            }
            selections.extend(private_history_selections_tx(tx)?);

            let mut idx = table_cursor.min(selections.len());
            let mut remaining = batch_rows;
            while idx < selections.len() && remaining > 0 {
                let (table, predicate) = &selections[idx];
                let sql = batched_delete_sql(table, predicate);
                let limit = i64::try_from(remaining).unwrap_or(i64::MAX);
                let deleted = tx
                    .execute(&sql, params![agent_id, limit])
                    .with_context(|| format!("clearing deletion-private table {table}"))?;
                remaining = remaining.saturating_sub(deleted);
                if deleted == 0 || remaining > 0 {
                    idx += 1;
                } else {
                    break;
                }
            }

            for (_, sql) in &guards {
                tx.execute_batch(sql)?;
            }
            ensure!(
                checked_fixed_delete_guards_tx(tx)? == guards,
                "deletion guards were not restored verbatim"
            );

            if idx >= selections.len() {
                finish_purge_tx(tx, agent_id, expected_incarnation, now)?;
                Ok((true, idx))
            } else {
                if !proof.purge_started {
                    write_proof_with_state_tx(
                        tx,
                        agent_id,
                        expected_incarnation,
                        false,
                        true,
                        now,
                    )?;
                }
                Ok((false, idx))
            }
        })?;
        db.evidence_cache().evict_agent(agent_id);
        if done {
            return Ok(());
        }
        table_cursor = next_cursor;
    }
}

fn without_rowid_primary_key(table: &str) -> Option<&'static [&'static str]> {
    match table {
        "current_read_prune_tombstones" => Some(&["agent_id", "family", "record_id"]),
        "input_evidence_prune_tombstones" => {
            Some(&["agent_id", "identity_incarnation", "family", "record_id"])
        }
        "acp_model_requests" => Some(&["agent_id"]),
        "provider_recovery_budget_baselines" => Some(&["agent_id", "root_message_id"]),
        "provider_recovery_successors" => Some(&["agent_id", "root_message_id", "source_turn_id"]),
        "queue_dispatch_order" => Some(&["agent_id", "message_id"]),
        "queue_injection_requests" => Some(&["agent_id", "message_id"]),
        "queue_message_dispositions" => Some(&["agent_id", "identity_incarnation", "message_id"]),
        _ => None,
    }
}

fn batched_delete_sql(table: &str, predicate: &str) -> String {
    let quoted_table = quoted(table);
    match without_rowid_primary_key(table) {
        Some([single_pk]) => {
            let col = quoted(single_pk);
            format!(
                "DELETE FROM {quoted_table}
                 WHERE {col} IN (
                   SELECT {col} FROM {quoted_table} WHERE ({predicate}) LIMIT ?2
                 )"
            )
        }
        Some(pk_cols) => {
            let cols = pk_cols
                .iter()
                .map(|col| quoted(col))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "DELETE FROM {quoted_table}
                 WHERE ({cols}) IN (
                   SELECT {cols} FROM {quoted_table} WHERE ({predicate}) LIMIT ?2
                 )"
            )
        }
        None => format!(
            "DELETE FROM {quoted_table}
             WHERE rowid IN (
               SELECT rowid FROM {quoted_table} WHERE ({predicate}) LIMIT ?2
             )"
        ),
    }
}

fn checked_fixed_delete_guards_tx(tx: &Transaction<'_>) -> Result<Vec<(String, String)>> {
    let mut guards = Vec::new();
    for &(name, table, expected_sql) in FIXED_DELETE_GUARDS {
        let actual: Option<(String, String)> = tx
            .query_row(
                "SELECT tbl_name,sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (actual_table, sql) =
            actual.with_context(|| format!("missing expected deletion guard {name}"))?;
        ensure!(
            actual_table == table && sql == expected_sql,
            "changed deletion guard {name}"
        );
        guards.push((name.to_owned(), sql));
    }
    let mut statement = tx.prepare(
        "SELECT name,tbl_name,sql FROM sqlite_master WHERE type='trigger'
         AND (tbl_name GLOB 'scheduling_*' OR tbl_name GLOB 'task_*')",
    )?;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (name, table, sql) = row?;
        // Conservative even for DELETE in a body/comment; never interpret
        // an unfamiliar trigger as a removable fixed guard.
        if sql.to_ascii_uppercase().contains("DELETE") {
            ensure!(
                FIXED_DELETE_GUARDS
                    .iter()
                    .any(|(known, _, _)| *known == name),
                "unknown deletion guard {name} on {table}"
            );
        }
    }
    Ok(guards)
}

/// Logical archive of exportable private history without changing the DB.
/// Purge-only internal records are not exported.
/// Text (including payload_json) is verbatim; BLOBs use a tagged byte array.
pub(crate) fn export_private_history(
    db: &RuntimeDb,
    agent_id: &str,
    expected_incarnation: u64,
) -> Result<serde_json::Value> {
    // Open a dedicated `query_only` DEFERRED snapshot so archive export can
    // read FTS5 virtual tables (`memory_documents_fts`) under one atomic
    // post-fence MVCC view without holding the SQLite write lock or occupying a
    // RuntimeDbWriteQueue turn.
    let mut connection = db.connection()?;
    connection.pragma_update(None, "query_only", true)?;
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    fenced_identity_tx(&tx, agent_id, expected_incarnation)?;
    let is_force = is_active_force_delete_job_tx(&tx, agent_id)?;
    assert_safe_ownership_inner(&tx, agent_id, true, None, is_force)
        .map_err(mark_ownership_assert)?;
    assert_payload_ownership_tx(&tx, agent_id)?;
    assert_search_schema_tx(&tx)?;
    let mut tables = serde_json::Map::new();
    for (table, predicate) in private_history_selections_tx(&tx)? {
        let mut statement = tx.prepare(&format!(
            "SELECT * FROM {} WHERE {predicate}",
            quoted(table)
        ))?;
        let names: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(String::from)
            .collect();
        let mut rows = statement.query([agent_id])?;
        let mut exported = Vec::new();
        while let Some(row) = rows.next()? {
            let mut object = serde_json::Map::new();
            for (index, name) in names.iter().enumerate() {
                use rusqlite::types::ValueRef;
                let value = match row.get_ref(index)? {
                    ValueRef::Null => serde_json::Value::Null,
                    ValueRef::Integer(value) => value.into(),
                    ValueRef::Real(value) => serde_json::Number::from_f64(value)
                        .context("non-finite SQLite number cannot be archived")?
                        .into(),
                    ValueRef::Text(value) => std::str::from_utf8(value)?.into(),
                    ValueRef::Blob(value) => serde_json::json!({"$sqlite_blob": value}),
                };
                object.insert(name.clone(), value);
            }
            exported.push(serde_json::Value::Object(object));
        }
        tables.insert(table.to_owned(), exported.into());
    }
    tx.commit()?;
    Ok(serde_json::json!({
        "format": "holon.agent-private-history.v1",
        "agent_id": agent_id,
        "incarnation": expected_incarnation,
        "tables": tables,
    }))
}

fn finish_purge_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    write_proof_with_state_tx(tx, agent_id, incarnation, true, false, now)?;
    assert_private_history_cleared_tx(tx, agent_id)
}

pub(super) const SEALED_PROJECTIONS: [&str; 4] = [
    "agent_brief_read_cursors",
    "memory_index_cursors",
    "operator_notifications",
    "operator_inbox_recent",
];

pub(super) const SEALED_DERIVED_PRIVATE_TABLES: [&str; 5] = [
    "agent_brief_read_cursors",
    "memory_index_cursors",
    "operator_notifications",
    "operator_inbox_recent",
    "provider_queue_parking",
];

pub(super) const SEALED_DERIVED_DEPENDENT_TABLES: [&str; 2] =
    ["provider_recovery_requests", "provider_recovery_episodes"];

/// Canonical passive state and policy tables cleared across incarnations ONLY
/// during explicit `finish_deleted_cleanup` on a sealed `Deleted` tombstone
/// (#6083). Dependency children (`*_rules`) precede their parent `*_records`
/// tables so explicit per-table deletes verify exact row counts before parent
/// deletion.
pub(super) const SEALED_PASSIVE_STATE_AND_POLICY_TABLES: [&str; 8] = [
    "agent_states",
    "agent_bootstraps",
    "agent_capability_policy_rules",
    "agent_capability_policy_records",
    "agent_message_policy_rules",
    "agent_message_policy_records",
    "agent_durability_records",
    "agent_lifecycle_attachment_records",
];

pub(super) fn assert_sealed_passive_agent_state_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    if !table_exists(tx, "agent_states")? {
        return Ok(());
    }
    let has_active_workspace_col = columns(tx, "agent_states")?
        .iter()
        .any(|c| c == "active_workspace_id");
    let sql = if has_active_workspace_col {
        "SELECT status, current_run_id, current_work_item_id, active_workspace_id, payload_json
         FROM agent_states WHERE agent_id = ?1"
    } else {
        "SELECT status, current_run_id, current_work_item_id, NULL, payload_json
         FROM agent_states WHERE agent_id = ?1"
    };
    let mut statement = tx.prepare(sql)?;
    let mut rows = statement.query([agent_id])?;
    while let Some(row) = rows.next()? {
        let status_col: String = row.get(0)?;
        let current_run_id_col: Option<String> = row.get(1)?;
        let current_work_item_id_col: Option<String> = row.get(2)?;
        let active_workspace_id_col: Option<String> = row.get(3)?;
        let payload_json: String = row.get(4)?;
        let state: AgentState = serde_json::from_str(&payload_json)
            .context("undecodable agent_states payload on sealed tombstone")?;
        let expected_active_ws = state
            .active_workspace_entry
            .as_ref()
            .map(|entry| entry.workspace_id.as_str());
        let active_ws_col_matches =
            !has_active_workspace_col || active_workspace_id_col.as_deref() == expected_active_ws;
        ensure!(
            state.id == agent_id
                && status_col == "stopped"
                && state.status == AgentStatus::Stopped
                && current_run_id_col.is_none()
                && state.current_run_id.is_none()
                && current_work_item_id_col.is_none()
                && state.current_work_item_id.is_none()
                && active_ws_col_matches
                && state.current_turn_id.is_none()
                && state.current_turn_work_item_id.is_none()
                && state.current_execution_binding.is_none()
                && state.sleeping_until.is_none()
                && state.pending_wake_hint.is_none()
                && state.inbox_wake.is_none()
                && state.worktree_session.is_none(),
            "agent_states is not a passive stopped state"
        );
        if let Some(active) = &state.active_workspace_entry {
            if active.projection_kind == crate::system::WorkspaceProjectionKind::GitWorktreeRoot
                && table_exists(tx, "execution_root_entries")?
            {
                let live_worktree: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM execution_root_entries
                        WHERE execution_root_id = ?1 AND removed_at IS NULL
                    )",
                    [&active.execution_root_id],
                    |r| r.get(0),
                )?;
                ensure!(
                    !live_worktree,
                    "agent_states still binds an unarchived git worktree root"
                );
            }
        }
    }
    Ok(())
}

fn purge_sealed_passive_state_and_policy_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected: &holon_domain::SealedIdCleanup,
) -> Result<()> {
    for (table, expected_count) in [
        ("agent_states", expected.agent_states),
        ("agent_bootstraps", expected.agent_bootstraps),
        (
            "agent_capability_policy_rules",
            expected.agent_capability_policy_rules,
        ),
        (
            "agent_capability_policy_records",
            expected.agent_capability_policy_records,
        ),
        (
            "agent_message_policy_rules",
            expected.agent_message_policy_rules,
        ),
        (
            "agent_message_policy_records",
            expected.agent_message_policy_records,
        ),
        (
            "agent_durability_records",
            expected.agent_durability_records,
        ),
        (
            "agent_lifecycle_attachment_records",
            expected.agent_lifecycle_attachment_records,
        ),
    ] {
        let deleted = if table_exists(tx, table)? {
            u64::try_from(tx.execute(
                &format!("DELETE FROM {} WHERE agent_id = ?1", quoted(table)),
                [agent_id],
            )?)
            .with_context(|| format!("deleted {table} count overflow"))?
        } else {
            0
        };
        ensure!(
            deleted == expected_count,
            "sealed {table} row set drifted before purge"
        );
    }
    Ok(())
}

/// Fast-fail indexed scan of non-sealed private tables for `sealed::inspect` so
/// conversational tombstones list all remaining private-table blockers in <1 ms
/// without scanning unindexed JSON expressions (`provider_recovery_*` and
/// `dispatch_memory_auto_commands`).
pub(super) fn collect_non_sealed_private_table_blockers_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Vec<String>> {
    let mut blockers = Vec::new();
    for &(table, owner) in PRIVATE_TABLES {
        if SEALED_DERIVED_PRIVATE_TABLES.contains(&table)
            || SEALED_PASSIVE_STATE_AND_POLICY_TABLES.contains(&table)
        {
            continue;
        }
        if !table_exists(tx, table)? {
            continue;
        }
        if table == "audit_events" {
            if exists(
                tx,
                "SELECT EXISTS(
                    SELECT 1 FROM audit_events
                    WHERE agent_id = ?1
                      AND (kind IS NULL OR kind NOT IN ('deletion_quiesce', 'agent_recreated'))
                )",
                agent_id,
            )? {
                blockers.push("private_history_residue:audit_events".to_owned());
            }
            continue;
        }
        if exists(
            tx,
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {owner} = ?1)"),
            agent_id,
        )? {
            blockers.push(format!("private_history_residue:{table}"));
        }
    }
    for (table, owner) in [
        ("subagent_cleanup_outbox", "parent_agent_id"),
        ("subagent_cleanup_observations", "parent_agent_id"),
        ("workspace_occupancies", "holder_agent_id"),
    ] {
        if table_exists(tx, table)?
            && exists(
                tx,
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {owner} = ?1)"),
                agent_id,
            )?
        {
            blockers.push(format!("private_history_residue:{table}"));
        }
    }
    if table_exists(tx, "scheduler_protocol_command_conflict_attempts")?
        && exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM scheduler_protocol_command_conflict_attempts
                     WHERE partition_kind = 'agent' AND partition_key = ?1)",
            agent_id,
        )?
    {
        blockers.push(
            "private_history_residue:scheduler_protocol_command_conflict_attempts".to_owned(),
        );
    }
    Ok(blockers)
}

fn purge_sealed_lifecycle_audits_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<(u64, u64)> {
    if !table_exists(tx, "audit_events")? {
        return Ok((0, 0));
    }
    let deleted_quiesce = tx.execute(
        "DELETE FROM audit_events WHERE agent_id = ?1 AND kind = 'deletion_quiesce'",
        [agent_id],
    )?;
    let deleted_recreated = tx.execute(
        "DELETE FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_recreated'",
        [agent_id],
    )?;
    Ok((
        u64::try_from(deleted_quiesce).context("deleted deletion_quiesce count overflow")?,
        u64::try_from(deleted_recreated).context("deleted agent_recreated count overflow")?,
    ))
}

fn assert_sealed_projection_ownership_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    if table_exists(tx, "operator_notifications")? {
        let invalid: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM operator_notifications
                WHERE agent_id = ?1
                  AND CASE
                      WHEN json_valid(payload_json) THEN
                          json_extract(payload_json, '$.agent_id') IS NOT agent_id
                          OR json_extract(payload_json, '$.notification_id') IS NOT notification_id
                      ELSE 1
                  END
            )",
            [agent_id],
            |r| r.get(0),
        )?;
        ensure!(
            !invalid,
            "malformed or conflicting operator_notifications row"
        );
    }
    if table_exists(tx, "operator_inbox_recent")? && table_exists(tx, "briefs")? {
        let foreign_brief: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM operator_inbox_recent r
                JOIN briefs b ON b.evidence_id = r.brief_id
                WHERE r.agent_id = ?1 AND b.agent_id != ?1
            )",
            [agent_id],
            |r| r.get(0),
        )?;
        ensure!(
            !foreign_brief,
            "operator_inbox_recent references another agent's brief"
        );
    }
    Ok(())
}

fn sweep_sealed_derived_tables_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    assert_sealed_projection_ownership_tx(tx, agent_id)?;
    for &(table, predicate) in PURGE_ONLY_TABLES {
        if table_exists(tx, table)? {
            tx.execute(
                &batched_delete_sql(table, predicate),
                params![agent_id, i64::MAX],
            )?;
        }
    }
    for (table, predicate) in private_history_selections_tx(tx)? {
        if SEALED_DERIVED_PRIVATE_TABLES.contains(&table)
            || SEALED_DERIVED_DEPENDENT_TABLES.contains(&table)
        {
            tx.execute(
                &batched_delete_sql(table, &predicate),
                params![agent_id, i64::MAX],
            )?;
        }
    }
    Ok(())
}

pub(super) fn check_sealed_projections_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
) -> Result<()> {
    fenced_identity_tx(tx, agent_id, incarnation)?;
    assert_execution_settled_tx(tx, agent_id)?;
    assert_no_live_resources_tx(tx, agent_id)?;
    assert_payload_ownership_tx(tx, agent_id)?;
    assert_sealed_projection_ownership_tx(tx, agent_id)?;
    assert_sealed_passive_agent_state_tx(tx, agent_id)?;
    assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
        tx,
        agent_id,
        None,
        None,
        SealedInspectionMode::FinishDeletedCleanup,
    )
}

pub(super) fn purge_sealed_projections_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    expected_counts: &holon_domain::SealedIdCleanup,
    now: DateTime<Utc>,
) -> Result<()> {
    check_sealed_projections_tx(tx, agent_id, incarnation)?;
    let (deleted_quiesce, deleted_recreated) = purge_sealed_lifecycle_audits_tx(tx, agent_id)?;
    ensure!(
        deleted_quiesce == expected_counts.deletion_quiesce_audits
            && deleted_recreated == expected_counts.agent_recreated_audits,
        "sealed lifecycle audit set drifted before purge"
    );
    purge_sealed_passive_state_and_policy_tx(tx, agent_id, expected_counts)?;
    sweep_sealed_derived_tables_tx(tx, agent_id)?;
    assert_private_history_cleared_after_proof_tx(tx, agent_id, None)?;
    finish_purge_tx(tx, agent_id, incarnation, now)
}

fn is_active_force_delete_job_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<bool> {
    Ok(table_exists(tx, "agent_force_delete_audits")?
        && table_exists(tx, "agent_deletion_jobs")?
        && tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM agent_deletion_jobs j
                JOIN agent_force_delete_audits f USING(deletion_id)
                WHERE j.agent_id = ?1
            )",
            [agent_id],
            |r| r.get::<_, bool>(0),
        )?)
}

/// Read-only preflight equivalent of the ownership, payload, and search-schema
/// invariants enforced by [`export_private_history`] at `Archive`.
pub(super) fn check_archive_ownership_readiness_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    let is_force = is_active_force_delete_job_tx(tx, agent_id)?;
    assert_safe_ownership_inner(tx, agent_id, true, None, is_force)
        .map_err(mark_ownership_assert)?;
    assert_payload_ownership_tx(tx, agent_id)?;
    assert_search_schema_tx(tx)
}

/// Read-only preflight equivalent of the pre-purge invariants enforced by
/// [`purge_private_history_with_batch_rows`] at `Index`, so `deletion-repair`
/// dry-run never reports `safe_to_repair = true` when re-queuing `Archive` or
/// `Index` would immediately trip a deterministic live-resource, ownership, or
/// schema check.
pub(super) fn check_index_pre_purge_readiness_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    purge_started: bool,
) -> Result<()> {
    assert_no_live_resources_tx(tx, agent_id)?;
    let is_force = is_active_force_delete_job_tx(tx, agent_id)?;
    assert_safe_ownership_inner(tx, agent_id, !purge_started, None, is_force)
        .map_err(mark_ownership_assert)?;
    assert_payload_ownership_tx(tx, agent_id)?;
    assert_search_schema_tx(tx)
}

fn force_detach_shared_blocking_records_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let is_force = table_exists(tx, "agent_force_delete_audits")?
        && table_exists(tx, "agent_deletion_jobs")?
        && tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM agent_deletion_jobs j
                JOIN agent_force_delete_audits f USING(deletion_id)
                WHERE j.agent_id = ?1
            )",
            [agent_id],
            |r| r.get::<_, bool>(0),
        )?;
    if !is_force {
        return Ok(());
    }
    let removed_reports = if table_exists(tx, "content_reports")? {
        tx.execute(
            "DELETE FROM content_reports WHERE agent_id = ?1",
            [agent_id],
        )?
    } else {
        0
    };
    let removed_delegations = if table_exists(tx, "work_item_delegations")? {
        tx.execute(
            "DELETE FROM work_item_delegations WHERE parent_agent_id = ?1 OR child_agent_id = ?1",
            [agent_id],
        )?
    } else {
        0
    };
    if removed_reports > 0 || removed_delegations > 0 {
        super::evidence::append_audit_event_tx(
            tx,
            None,
            &crate::types::AuditEvent::legacy(
                "agent_force_delete_shared_records_detached",
                serde_json::json!({
                    "agent_id": agent_id,
                    "removed_content_reports": removed_reports,
                    "removed_work_item_delegations": removed_delegations,
                }),
            ),
        )?;
    }
    Ok(())
}

/// Atomic finalize convergence: sweeps any post-Index derived/projection
/// stragglers (cursors, notifications, internal recovery accounting) and, if
/// all exportable private/shared history is provably 0-row cleared, mints a
/// missing `CleanupProof` before enforcing the unmodified clearance assertion.
/// Never erases unpurged conversational content when an archive was requested
/// and never bypasses `assert_private_history_cleared_tx`.
pub(crate) fn reconcile_and_verify_finalize_cleanup_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
    now: DateTime<Utc>,
) -> Result<()> {
    let agent_id = &identity.agent_id;
    force_detach_shared_blocking_records_tx(tx, agent_id)?;
    let existing_proof = proof_tx(tx, agent_id)?;
    let has_current_purged_proof = existing_proof.as_ref().is_some_and(|p| {
        p.incarnation == identity.incarnation && p.settled && p.purged && !p.purge_started
    });
    if has_current_purged_proof {
        let _ = super::agent_deletion_repair::rehome_proven_post_purge_target_audits_tx(
            tx, identity, job,
        )?;
    }
    let can_sweep_and_mint = has_current_purged_proof || job.archive_path.is_none() || {
        job.archive_path.as_ref().is_some_and(|p| p.exists())
            || job.cleanup_deferred.iter().any(|r| r == "unsafe_home")
    };
    if can_sweep_and_mint
        && fenced_identity_tx(tx, agent_id, identity.incarnation).is_ok()
        && assert_execution_settled_tx(tx, agent_id).is_ok()
        && assert_no_live_resources_tx(tx, agent_id).is_ok()
        && assert_payload_ownership_tx(tx, agent_id).is_ok()
        && assert_sealed_projection_ownership_tx(tx, agent_id).is_ok()
        && assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
            tx,
            agent_id,
            None,
            None,
            SealedInspectionMode::FinalizeDerivedStragglers,
        )
        .is_ok()
    {
        sweep_sealed_derived_tables_tx(tx, agent_id)?;
        if !has_current_purged_proof
            && assert_private_history_cleared_after_proof_tx(tx, agent_id, None).is_ok()
        {
            write_proof_with_state_tx(tx, agent_id, identity.incarnation, true, false, now)?;
        }
    }
    assert_private_history_cleared_tx(tx, agent_id)
}

fn private_history_selections_tx(tx: &Transaction<'_>) -> Result<Vec<(&'static str, String)>> {
    let mut selections = Vec::new();
    for &(table, predicate) in DOMAIN_DEPENDENT_TABLES.iter().chain(DEPENDENT_TABLES) {
        if table_exists(tx, table)? {
            selections.push((table, predicate.to_owned()));
        }
    }
    for &(table, owner) in PRIVATE_TABLES {
        if table_exists(tx, table)? {
            selections.push((table, format!("{} = ?1", quoted(owner))));
        }
    }
    for &(table, predicate) in COMMAND_DEPENDENT_TABLES {
        if table_exists(tx, table)? {
            selections.push((table, predicate.to_owned()));
        }
    }
    Ok(selections)
}

/// Read-only recovery gate; missing proof or open execution is never repaired.
pub(crate) fn assert_execution_settled(db: &RuntimeDb, agent_id: &str) -> Result<()> {
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        let identity = identity_tx(&tx, agent_id)?;
        fenced_identity_tx(&tx, agent_id, identity.incarnation)?;
        let proof = proof_tx(&tx, agent_id)?.context("deletion execution has not been settled")?;
        ensure!(
            proof.incarnation == identity.incarnation && proof.settled,
            "deletion execution settlement proof does not match incarnation"
        );
        assert_execution_settled_tx(&tx, agent_id)
    })
}

/// Drop only the exact fenced target's passive projection. This is not a
/// retirement authorization: the normal guard still checks every reference
/// when recording removal intent and when archiving the registration.
pub(crate) fn detach_workspace_projection(
    db: &RuntimeDb,
    job: &AgentDeletionJob,
    root: &ExecutionRootEntry,
) -> Result<()> {
    db.transaction(|tx| detach_workspace_projection_tx(tx, job, root, false))
}

fn detach_workspace_projection_tx(
    tx: &Transaction<'_>,
    job: &AgentDeletionJob,
    root: &ExecutionRootEntry,
    resolution: bool,
) -> Result<()> {
    let agent_id = job.agent_id.as_str();
    let Some(mut state) = payloads::<AgentState>(tx, "agent_states", agent_id)?.pop() else {
        return Ok(());
    };
    let Some(projection) = &state.active_workspace_entry else {
        return Ok(());
    };
    if projection.execution_root_id != root.execution_root_id {
        return Ok(());
    }
    ensure!(
        state.id == agent_id
            && projection.workspace_id == root.workspace_id
            && projection.execution_root == root.filesystem_path
            && projection.projection_kind == root.root_kind,
        "deletion projection does not match the registered execution root"
    );
    let proof = proof_tx(tx, agent_id)?.context("deletion execution has not been settled")?;
    let identity = fenced_identity_tx(tx, agent_id, proof.incarnation)?;
    ensure!(proof.settled, "deletion execution has not been settled");
    let payload: String = tx.query_row(
        "SELECT payload_json FROM agent_deletion_jobs
             WHERE agent_id = ?1 AND deletion_id = ?2 AND status = ?3 AND phase = ?4",
        params![
            agent_id,
            job.deletion_id,
            super::repositories::enum_string(&job.status)?,
            super::repositories::enum_string(&job.phase)?
        ],
        |row| row.get(0),
    )?;
    ensure!(
        (resolution
            || (job.status == AgentDeletionStatus::Running
                && job.phase == AgentDeletionPhase::Workspace))
            && serde_json::from_str::<AgentDeletionJob>(&payload)? == *job
            && identity.created_at <= job.created_at,
        "workspace projection detach requires the current deletion checkpoint"
    );
    assert_execution_settled_tx(tx, agent_id)?;
    ensure!(
        state.current_run_id.is_none()
            && state.current_turn_id.is_none()
            && state.current_execution_binding.is_none(),
        "workspace projection detach requires inactive agent state"
    );
    let current: String = tx.query_row(
        "SELECT payload_json FROM execution_root_entries WHERE execution_root_id = ?1",
        [&root.execution_root_id],
        |row| row.get(0),
    )?;
    ensure!(
        decode_execution_root_entry_payload(&current)? == *root && root.removed_at.is_none(),
        "execution root registration changed before deletion projection detach"
    );
    state.active_workspace_entry = None;
    if state
        .worktree_session
        .as_ref()
        .is_some_and(|session| session.worktree_path == root.filesystem_path)
    {
        state.worktree_session = None;
    }
    upsert_agent_state_tx(tx, &state)
}

#[path = "agent_deletion_cleanup/conflict_resolution.rs"]
pub(crate) mod conflict_resolution;
pub(crate) mod handoff;
#[path = "agent_deletion_cleanup/workspace_resume.rs"]
mod workspace_resume;
#[path = "agent_deletion_cleanup/worktree_resolution.rs"]
mod worktree_resolution;

/// Unlike the coordinator's boolean probe, recreation cannot treat a read
/// failure or an ambiguous owner as permission to start cleanup.
pub(super) fn recreation_needs_repair_tx(
    tx: &Transaction<'_>,
    tombstone: &AgentIdentityRecord,
) -> Result<bool> {
    let agent_id = &tombstone.agent_id;
    let current = fenced_identity_tx(tx, agent_id, tombstone.incarnation)
        .context("cannot verify deleted incarnation")?;
    ensure!(
        current.status == AgentRegistryStatus::Deleted && current.revision == tombstone.revision,
        "deleted identity changed before cleanup admission"
    );
    if let Some(proof) = proof_tx(tx, agent_id).context("cannot read private history proof")? {
        ensure!(
            proof.incarnation == current.incarnation,
            "private history proof belongs to a different incarnation"
        );
        if proof.purged {
            ensure!(proof.settled, "inconsistent private history proof");
            return Ok(false);
        }
    }
    assert_safe_ownership_tx(tx, agent_id)
        .and_then(|()| assert_payload_ownership_tx(tx, agent_id))
        .context("cannot verify private history ownership")?;
    Ok(true)
}

/// Typed proof-absence error for a same-incarnation `Deleted` tombstone whose
/// private-history cleanup proof is missing or not yet purged. Background
/// residue scanning defers eligible completed `CleanupRepair` jobs to explicit
/// recreation (which re-validates incarnation and ownership in a writer
/// transaction and admits at most one `agent_create_proof_repair`) instead of
/// parking them in `NeedsAttention` or scanning private tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairableCleanupProofError {
    Missing,
    Incomplete,
}

impl std::fmt::Display for RepairableCleanupProofError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("private history cleanup proof is missing"),
            Self::Incomplete => f.write_str("private history cleanup proof is stale or incomplete"),
        }
    }
}

impl std::error::Error for RepairableCleanupProofError {}

fn verify_private_history_proof_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let identity = identity_tx(tx, agent_id)?;
    fenced_identity_tx(tx, agent_id, identity.incarnation)?;
    let Some(proof) = proof_tx(tx, agent_id)? else {
        if identity.status == AgentRegistryStatus::Deleted {
            return Err(anyhow::Error::new(RepairableCleanupProofError::Missing));
        }
        bail!("private history cleanup proof is missing");
    };
    ensure!(
        proof.incarnation == identity.incarnation,
        "private history cleanup proof is stale or incomplete"
    );
    if proof.purged {
        ensure!(
            proof.settled && !proof.purge_started,
            "private history cleanup proof is stale or incomplete"
        );
        return Ok(());
    }
    if identity.status == AgentRegistryStatus::Deleted {
        return Err(anyhow::Error::new(RepairableCleanupProofError::Incomplete));
    }
    bail!("private history cleanup proof is stale or incomplete")
}
/// Read-only legacy completion audit. Errors mean cleanup is not proven.
pub(crate) fn assert_private_history_cleared(db: &RuntimeDb, agent_id: &str) -> Result<()> {
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        assert_private_history_cleared_tx(&tx, agent_id)
    })
}

/// Verify `assert_private_history_cleared_tx` across a batch of candidate agent
/// IDs under one shared read snapshot, scanning `dispatch_memory_auto_commands`
/// at most once for the whole batch instead of once per agent.
pub(crate) fn verify_private_history_cleared_batch(
    db: &RuntimeDb,
    agent_ids: &[String],
) -> Result<std::collections::BTreeMap<String, Result<()>>> {
    if agent_ids.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        verify_private_history_cleared_batch_tx(&tx, agent_ids)
    })
}

pub(crate) fn verify_private_history_cleared_batch_tx(
    tx: &Transaction<'_>,
    agent_ids: &[String],
) -> Result<std::collections::BTreeMap<String, Result<()>>> {
    let mut outcomes = std::collections::BTreeMap::new();
    if agent_ids.len() == 1 {
        let id = &agent_ids[0];
        outcomes.insert(id.clone(), assert_private_history_cleared_tx(tx, id));
        return Ok(outcomes);
    }

    // Check cheap per-agent identity/proof prerequisites first so we only scan
    // `dispatch_memory_auto_commands` if at least two candidates actually reach
    // `assert_safe_ownership_tx`.
    let mut proof_ready_ids = Vec::with_capacity(agent_ids.len());
    for agent_id in agent_ids {
        if outcomes.contains_key(agent_id) {
            continue;
        }
        match verify_private_history_proof_tx(tx, agent_id) {
            Ok(()) => proof_ready_ids.push(agent_id.clone()),
            Err(err) => {
                outcomes.insert(agent_id.clone(), Err(err));
            }
        }
    }

    let precomputed_auto = if proof_ready_ids.len() >= 2 {
        Some(precompute_auto_side_mismatches_tx(tx))
    } else {
        None
    };

    for agent_id in proof_ready_ids {
        let res = match &precomputed_auto {
            Some(Ok(mismatched_agents)) => assert_private_history_cleared_after_proof_tx(
                tx,
                &agent_id,
                Some(mismatched_agents),
            ),
            Some(Err(sql_error_message)) => {
                // Fail closed if `dispatch_memory_auto_commands` has malformed JSON
                // or raised a storage error during the batch scan. Re-run the
                // single-agent path so error classification (`rusqlite::Error` vs
                // ownership assertion) stays identical to `assert_private_history_cleared_tx`.
                let _ = sql_error_message;
                assert_private_history_cleared_after_proof_tx(tx, &agent_id, None)
            }
            None => assert_private_history_cleared_after_proof_tx(tx, &agent_id, None),
        };
        outcomes.insert(agent_id, res);
    }
    Ok(outcomes)
}

/// Summary of the persisted per-agent deletion cleanup proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupProofSummary {
    pub incarnation: u64,
    pub settled: bool,
    pub purged: bool,
    pub purge_started: bool,
}

/// Structured read outcome for the per-agent cleanup proof so callers can
/// distinguish absent legacy proofs, valid proofs, corrupt JSON, and SQLite
/// storage read errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CleanupProofRead {
    Missing,
    Present(CleanupProofSummary),
    Corrupt(String),
}

/// Structured classification for worker recovery before executing a persisted
/// deletion phase.
#[derive(Debug)]
pub(crate) enum DeletionPhaseRecoveryCheck {
    /// Same-incarnation proof and live verification passed; keep persisted phase.
    Ready,
    /// Pre-proof legacy job (or legacy settlement proof missing triggered-wait
    /// cancellation before purge started); safe to restart at the cancellation gate.
    LegacyRestartRequired { reason: String },
    /// Same-incarnation `CleanupRepair` already settled and purged private history,
    /// so resume directly at `Index` rather than replaying settlement writers.
    ResumeAtIndex { reason: String },
    /// Proof conflict, incomplete purge past `Index`, or real private residue /
    /// ownership failure after completed purge. Must park at the current phase
    /// instead of rewinding into earlier phases.
    Blocked { error: anyhow::Error },
}

pub(crate) fn is_storage_or_io_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<rusqlite::Error>().is_some()
            || cause.downcast_ref::<std::io::Error>().is_some()
    })
}

pub(crate) fn read_cleanup_proof_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<CleanupProofRead> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [proof_key(agent_id)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(CleanupProofRead::Missing);
    };
    match serde_json::from_str::<CleanupProof>(&payload) {
        Ok(proof) => Ok(CleanupProofRead::Present(CleanupProofSummary {
            incarnation: proof.incarnation,
            settled: proof.settled,
            purged: proof.purged,
            purge_started: proof.purge_started,
        })),
        Err(error) => Ok(CleanupProofRead::Corrupt(error.to_string())),
    }
}

/// Classify whether a deletion job can continue at `phase`, requires a
/// legitimate legacy restart, should jump a `CleanupRepair` to `Index`, or
/// must park blocked without rewinding. Storage/IO read errors propagate as
/// `Err` so callers never mistake a read failure for missing proof or clean state.
pub(crate) fn check_deletion_phase_recovery(
    db: &RuntimeDb,
    agent_id: &str,
    phase: AgentDeletionPhase,
    mode: crate::types::AgentDeletionMode,
    has_command_leases: bool,
) -> Result<DeletionPhaseRecoveryCheck> {
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        check_deletion_phase_recovery_tx(&tx, agent_id, phase, mode, has_command_leases)
    })
}

fn check_deletion_phase_recovery_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    phase: AgentDeletionPhase,
    _mode: crate::types::AgentDeletionMode,
    has_command_leases: bool,
) -> Result<DeletionPhaseRecoveryCheck> {
    if phase <= AgentDeletionPhase::Quiesce {
        if phase == AgentDeletionPhase::Quiesce
            || (phase == AgentDeletionPhase::Fence && !has_command_leases)
        {
            let identity = match optional_identity_tx(tx, agent_id)? {
                Ok(Some(identity)) => identity,
                Ok(None) | Err(_) => return Ok(DeletionPhaseRecoveryCheck::Ready),
            };
            if let CleanupProofRead::Present(proof) = read_cleanup_proof_tx(tx, agent_id)? {
                if proof.incarnation == identity.incarnation
                    && proof.settled
                    && proof.purged
                    && !proof.purge_started
                    && fenced_identity_tx(tx, agent_id, identity.incarnation).is_ok()
                {
                    return Ok(DeletionPhaseRecoveryCheck::ResumeAtIndex {
                        reason: "deletion job already has a current same-incarnation purge proof"
                            .to_owned(),
                    });
                }
            }
        }
        return Ok(DeletionPhaseRecoveryCheck::Ready);
    }

    let identity = match optional_identity_tx(tx, agent_id)? {
        Ok(Some(identity)) => identity,
        Ok(None) => {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!("deletion identity not found"),
            });
        }
        Err(error) => return Ok(DeletionPhaseRecoveryCheck::Blocked { error }),
    };
    if let Err(error) = fenced_identity_tx(tx, agent_id, identity.incarnation) {
        if is_storage_or_io_error(&error) {
            return Err(error);
        }
        return Ok(DeletionPhaseRecoveryCheck::Blocked { error });
    }

    let proof = match read_cleanup_proof_tx(tx, agent_id)? {
        CleanupProofRead::Missing => None,
        CleanupProofRead::Present(proof) => Some(proof),
        CleanupProofRead::Corrupt(detail) => {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!("private history cleanup proof is unreadable: {detail}"),
            });
        }
    };

    if phase > AgentDeletionPhase::Index {
        let Some(proof) = proof else {
            return Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired {
                reason: "private history cleanup proof is missing".to_owned(),
            });
        };
        if proof.incarnation != identity.incarnation {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!(
                    "private history cleanup proof belongs to incarnation {}, expected {}",
                    proof.incarnation,
                    identity.incarnation
                ),
            });
        }
        if !proof.settled {
            if proof.purged || proof.purge_started {
                return Ok(DeletionPhaseRecoveryCheck::Blocked {
                    error: anyhow::anyhow!("inconsistent private history cleanup proof"),
                });
            }
            return Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired {
                reason: "deletion execution has not been settled".to_owned(),
            });
        }
        if proof.purge_started && !proof.purged {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!("private history purge started but did not complete"),
            });
        }
        if !proof.purged {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!("private history cleanup proof is incomplete"),
            });
        }
        return match assert_private_history_cleared_after_proof_tx(tx, agent_id, None) {
            Ok(()) => Ok(DeletionPhaseRecoveryCheck::Ready),
            Err(error) if is_storage_or_io_error(&error) => Err(error),
            Err(error) => Ok(DeletionPhaseRecoveryCheck::Blocked { error }),
        };
    }

    // Ingress..=Index require a current same-incarnation execution settlement proof.
    let Some(proof) = proof else {
        return Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired {
            reason: "deletion execution has not been settled".to_owned(),
        });
    };
    if proof.incarnation != identity.incarnation {
        return Ok(DeletionPhaseRecoveryCheck::Blocked {
            error: anyhow::anyhow!(
                "deletion execution settlement proof belongs to incarnation {}, expected {}",
                proof.incarnation,
                identity.incarnation
            ),
        });
    }
    if !proof.settled {
        if proof.purged || proof.purge_started {
            return Ok(DeletionPhaseRecoveryCheck::Blocked {
                error: anyhow::anyhow!("inconsistent private history cleanup proof"),
            });
        }
        return Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired {
            reason: "deletion execution has not been settled".to_owned(),
        });
    }
    match assert_execution_settled_tx(tx, agent_id) {
        Ok(()) => Ok(DeletionPhaseRecoveryCheck::Ready),
        Err(error) if is_storage_or_io_error(&error) => Err(error),
        Err(error) if proof.purged || proof.purge_started => {
            Ok(DeletionPhaseRecoveryCheck::Blocked { error })
        }
        Err(error) => Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired {
            reason: error.to_string(),
        }),
    }
}

fn optional_identity_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<std::result::Result<Option<AgentIdentityRecord>, anyhow::Error>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(Ok(None));
    };
    let identity: AgentIdentityRecord = match serde_json::from_str(&payload) {
        Ok(identity) => identity,
        Err(error) => {
            return Ok(Err(anyhow::anyhow!(
                "unreadable canonical identity payload: {error}"
            )));
        }
    };
    if identity.agent_id != agent_id {
        return Ok(Err(anyhow::anyhow!(
            "canonical identity ownership mismatch"
        )));
    }
    Ok(Ok(Some(identity)))
}

/// Read-only inspection of private-history cleanup proof and residual rows for
/// diagnostic surfaces (such as `deletion-repair` on a `Deleted` identity).
/// Uses the exact same ownership and table checks as
/// [`assert_private_history_cleared_tx`] without mutating state or forging proof.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PrivateHistoryCleanupDiagnostic {
    pub(crate) proof_missing: bool,
    pub(crate) proof_incomplete: bool,
    pub(crate) residual_table: Option<String>,
    pub(crate) verification_blocker: Option<String>,
}

pub(crate) fn inspect_private_history_cleanup_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
) -> Result<PrivateHistoryCleanupDiagnostic> {
    let mut diag = PrivateHistoryCleanupDiagnostic::default();
    match proof_tx(tx, &identity.agent_id)? {
        None => diag.proof_missing = true,
        Some(proof)
            if proof.incarnation != identity.incarnation
                || !proof.settled
                || !proof.purged
                || proof.purge_started =>
        {
            diag.proof_incomplete = true;
        }
        Some(_) => {}
    }
    for &(table, owner) in PRIVATE_TABLES {
        if table_exists(tx, table)?
            && exists(
                tx,
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {owner} = ?1)"),
                &identity.agent_id,
            )?
        {
            diag.residual_table = Some(table.to_owned());
            return Ok(diag);
        }
    }
    if let Err(err) = assert_private_history_cleared_after_proof_tx(tx, &identity.agent_id, None) {
        let msg = format!("{err:#}");
        if let Some(table) = msg.strip_prefix("private history remains in ") {
            diag.residual_table = Some(table.trim().to_owned());
        } else if msg.contains("private scheduler conflict history remains") {
            diag.residual_table = Some("scheduler_protocol_command_conflict_attempts".to_owned());
        } else {
            diag.verification_blocker = Some("private_history_verification_failed".to_owned());
        }
    }
    Ok(diag)
}

/// Reincarnation must call this inside its identity replacement writer transaction.
/// A completed legacy job alone is not proof that content was erased.
pub(crate) fn assert_private_history_cleared_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    verify_private_history_proof_tx(tx, agent_id)?;
    assert_private_history_cleared_after_proof_tx(tx, agent_id, None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SealedInspectionMode {
    /// Full private-history verification with zero derived-table or lifecycle-audit exclusions.
    None,
    /// Ordinary `Finalize` derived-table straggler check (`SEALED_DERIVED_*` and
    /// `PURGE_ONLY_TABLES` only; never `audit_events`).
    FinalizeDerivedStragglers,
    /// Explicit `finish_deleted_cleanup` preflight (#6047): allows derived
    /// projections plus target-scoped `deletion_quiesce` and `agent_recreated`
    /// rows in `audit_events`.
    FinishDeletedCleanup,
}

impl SealedInspectionMode {
    fn skips_derived_projections(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Read-only inspection helper for deletion repair: checks every private table,
/// dependent table, ownership rule, and search schema while excluding ONLY the
/// exact proven legacy `agent_deletion_repair` audit IDs that `apply` will
/// re-home to host scope before running the full unmodified
/// `assert_private_history_cleared_tx`.
pub(crate) fn assert_private_history_cleared_except_proven_repair_audits_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    proven_legacy_repair_audit_ids: &std::collections::BTreeSet<String>,
) -> Result<()> {
    assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
        tx,
        agent_id,
        None,
        Some(proven_legacy_repair_audit_ids),
        SealedInspectionMode::None,
    )
}

pub(crate) fn assert_private_history_cleared_after_proof_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
        tx,
        agent_id,
        precomputed_auto_mismatches,
        None,
        SealedInspectionMode::None,
    )
}

fn assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
    proven_legacy_repair_audit_ids: Option<&std::collections::BTreeSet<String>>,
    sealed_mode: SealedInspectionMode,
) -> Result<()> {
    assert_safe_ownership_with_auto_cache_tx(tx, agent_id, precomputed_auto_mismatches)?;
    assert_search_schema_tx(tx)?;
    for (table, owner) in PRIVATE_TABLES {
        if (sealed_mode.skips_derived_projections()
            && SEALED_DERIVED_PRIVATE_TABLES.contains(table))
            || (sealed_mode == SealedInspectionMode::FinishDeletedCleanup
                && SEALED_PASSIVE_STATE_AND_POLICY_TABLES.contains(table))
        {
            continue;
        }
        if !table_exists(tx, table)? {
            continue;
        }
        if *table == "audit_events" {
            if sealed_mode == SealedInspectionMode::FinishDeletedCleanup {
                if exists(
                    tx,
                    "SELECT EXISTS(
                        SELECT 1 FROM audit_events
                        WHERE agent_id = ?1
                          AND (kind IS NULL OR kind NOT IN ('deletion_quiesce', 'agent_recreated'))
                    )",
                    agent_id,
                )? {
                    bail!("private history remains in audit_events");
                }
                continue;
            }
            if let Some(allowed) = proven_legacy_repair_audit_ids {
                let mut statement =
                    tx.prepare("SELECT audit_event_id FROM audit_events WHERE agent_id = ?1")?;
                let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
                for audit_event_id in rows {
                    let audit_event_id = audit_event_id?;
                    if !allowed.contains(&audit_event_id) {
                        bail!("private history remains in audit_events");
                    }
                }
                continue;
            }
        }
        if exists(
            tx,
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {owner} = ?1)"),
            agent_id,
        )? {
            bail!("private history remains in {table}");
        }
    }
    for &(table, predicate) in DOMAIN_DEPENDENT_TABLES
        .iter()
        .chain(COMMAND_DEPENDENT_TABLES)
        .chain(PURGE_ONLY_TABLES)
    {
        if sealed_mode.skips_derived_projections()
            && (SEALED_DERIVED_DEPENDENT_TABLES.contains(&table)
                || PURGE_ONLY_TABLES.iter().any(|(name, _)| *name == table))
        {
            continue;
        }
        if table_exists(tx, table)? {
            ensure!(
                !exists(
                    tx,
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM {} WHERE {predicate})",
                        quoted(table)
                    ),
                    agent_id,
                )?,
                "private history remains in {table}"
            );
        }
    }
    for (table, owner) in [
        ("subagent_cleanup_outbox", "parent_agent_id"),
        ("subagent_cleanup_observations", "parent_agent_id"),
        ("workspace_occupancies", "holder_agent_id"),
    ] {
        ensure!(
            !exists(
                tx,
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {owner} = ?1)"),
                agent_id
            )?,
            "private history remains in {table}"
        );
    }
    ensure!(
        !exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM scheduler_protocol_command_conflict_attempts
                     WHERE partition_kind = 'agent' AND partition_key = ?1)",
            agent_id
        )?,
        "private scheduler conflict history remains"
    );
    Ok(())
}

fn identity_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<AgentIdentityRecord> {
    let payload: String = tx.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )?;
    let identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
    ensure!(
        identity.agent_id == agent_id,
        "canonical identity ownership mismatch"
    );
    Ok(identity)
}

fn fenced_identity_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected_incarnation: u64,
) -> Result<AgentIdentityRecord> {
    let identity = identity_tx(tx, agent_id)?;
    ensure!(
        identity.incarnation == expected_incarnation
            && matches!(
                identity.status,
                AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
            ),
        "private cleanup requires the expected deleting/deleted incarnation"
    );
    ensure!(
        exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM agent_identities
                    WHERE agent_id = ?1 AND status IN ('deleting','deleted'))",
            agent_id
        )?,
        "canonical identity status index mismatch"
    );
    Ok(identity)
}

pub(crate) fn assert_execution_settled_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    for (table, predicate) in [
        ("turn_records", "terminal_kind IS NULL"),
        (
            "queue_entries",
            "status IN ('queued','dequeued','interrupted')",
        ),
        ("execution_protocol_attempts", "lifecycle_state = 'open'"),
        (
            "execution_protocol_work_items",
            "lifecycle_state = 'in_flight'",
        ),
        ("task_result_settlements", "state = 'caller_admitted'"),
        ("wait_conditions", "status IN ('active','triggered')"),
        (
            "scheduler_activations",
            "lifecycle_state IN ('admitted','running','settlement_missing')",
        ),
    ] {
        ensure!(
            !exists(
                tx,
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {table} WHERE agent_id = ?1 AND {predicate})"
                ),
                agent_id
            )?,
            "unsettled deletion execution in {table}"
        );
    }
    Ok(())
}

pub(crate) fn assert_no_live_resources_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let v2_handed_off: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM deletion_handoffs h
            JOIN agent_identities i
              ON i.agent_id = h.agent_id
             AND h.incarnation = COALESCE(json_extract(i.payload_json, '$.incarnation'), 1)
            WHERE h.agent_id = ?1
              AND h.policy_version >= 2
              AND h.handed_off_at IS NOT NULL
        )",
        [agent_id],
        |row| row.get(0),
    )?;
    for sql in [
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling'))",
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE agent_id = ?1 AND state != 'completed')",
        "SELECT EXISTS(SELECT 1 FROM timers WHERE agent_id = ?1 AND status IN ('active','paused'))",
        "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active','triggered'))",
        "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued','dispatched'))",
    ] {
        ensure!(!exists(tx, sql, agent_id)?, "deletion still has live resources");
    }
    // Legacy v1 / unversioned deletions still require `workspace_occupancies` to
    // be released before private-history purge. Under #5843 policy v2, stale or
    // mismatched occupancy rows are neither an entitlement nor a veto once
    // Workspace handoff has proven effective revocation (`handed_off_at IS NOT NULL`).
    if !v2_handed_off {
        ensure!(
            !exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM workspace_occupancies WHERE holder_agent_id = ?1 AND released_at IS NULL)",
                agent_id
            )?,
            "deletion still has live resources"
        );
    }
    Ok(())
}

// Shared registries and monotonic counters contain no conversation content.
// Their references remain valid because the identity tombstone is retained.
const RETAINED_TABLES: &[&str] = &[
    "agent_identities",
    "agent_identity_reservations",
    "agent_deletion_jobs",
    "agent_force_delete_audits",
    "deletion_handoffs",
    "agent_lineages",
    "agent_supervisions",
    // Append-only usage history: the ledger spec keeps attempts out of the
    // agent's private history and only bounds them through retention.
    "usage_attempts",
    "workspace_entries",
];

fn columns(tx: &Transaction<'_>, table: &str) -> Result<Vec<String>> {
    // Reader authorization forbids PRAGMAs, including table-valued variants.
    let statement = tx.prepare(&format!("SELECT * FROM {} LIMIT 0", quoted(table)))?;
    Ok(statement
        .column_names()
        .into_iter()
        .map(String::from)
        .collect())
}

fn tables(tx: &Transaction<'_>) -> Result<Vec<String>> {
    let mut statement =
        tx.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
    let result = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(result)
}

fn quoted(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn has_deletion_ownership_rule(table: &str) -> bool {
    table == FINALIZE_ARTIFACT_TABLE
        || PRIVATE_TABLES.iter().any(|(name, _)| *name == table)
        || DEPENDENT_TABLES
            .iter()
            .chain(DOMAIN_DEPENDENT_TABLES)
            .chain(COMMAND_DEPENDENT_TABLES)
            .chain(PURGE_ONLY_TABLES)
            .any(|(name, _)| *name == table)
        || RETAINED_TABLES.contains(&table)
        || matches!(
            table,
            "subagent_cleanup_observations"
                | "subagent_cleanup_outbox"
                | "workspace_occupancies"
                | "content_reports"
                | "work_item_delegations"
                // Retired history ACK storage is inert, even when old rows remain.
                | "event_history_acks"
        )
}

fn is_deletion_owner_column(column: &str) -> bool {
    matches!(
        column,
        "agent_id"
            | "owner_agent_id"
            | "target_agent_id"
            | "holder_agent_id"
            | "parent_agent_id"
            | "child_agent_id"
            | "supervisor_agent_id"
    )
}

fn unclassified_ownership_schema(tx: &Transaction<'_>) -> Result<Vec<(String, Vec<String>)>> {
    let mut unclassified = Vec::new();
    for table in tables(tx)? {
        if has_deletion_ownership_rule(&table) {
            continue;
        }
        let owners: Vec<_> = columns(tx, &table)?
            .into_iter()
            // A future ownerless capture must not bypass classification.
            .filter(|column| is_deletion_owner_column(column) || column == "seed_id")
            .collect();
        if !owners.is_empty() {
            unclassified.push((table, owners));
        }
    }
    Ok(unclassified)
}

fn assert_safe_ownership_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    assert_safe_ownership_with_auto_cache_tx(tx, agent_id, None)
}

fn assert_safe_ownership_with_auto_cache_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    assert_safe_ownership_inner(tx, agent_id, true, precomputed_auto_mismatches, false)
        .map_err(mark_ownership_assert)
}

fn assert_safe_ownership_without_commands_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    assert_safe_ownership_inner(tx, agent_id, false, None, false).map_err(mark_ownership_assert)
}

/// Mark an ownership invariant violation, but keep a storage/IO failure on the
/// retryable path: a busy lock is not an ownership decision.
fn mark_ownership_assert(error: anyhow::Error) -> anyhow::Error {
    if is_storage_or_io_error(&error) {
        error
    } else {
        mark_ownership_unresolved(error)
    }
}

fn assert_safe_ownership_inner(
    tx: &Transaction<'_>,
    agent_id: &str,
    check_commands: bool,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
    allow_force_detachable_shared_records: bool,
) -> Result<()> {
    if check_commands {
        assert_command_ownership_with_auto_cache_tx(tx, agent_id, precomputed_auto_mismatches)?;
    }
    if table_exists(tx, "source_revision_repair_block_sources")? {
        ensure!(
            !exists(
                tx,
                "SELECT EXISTS(SELECT 1
                 FROM source_revision_repair_block_sources s
                 LEFT JOIN source_revision_repair_blocks p ON p.episode_id = s.episode_id
                 WHERE (s.agent_id = ?1 OR p.agent_id = ?1)
                   AND (p.episode_id IS NULL OR s.agent_id != p.agent_id
                        OR s.incarnation != p.incarnation))",
                agent_id,
            )?,
            "contradictory deletion ownership in source_revision_repair_block_sources"
        );
    }
    // These records belong jointly to another principal, not just to this agent.
    // On `--force` jobs, `content_reports` and `work_item_delegations` are
    // detached with host audit at the start of `Index` purge.
    if !allow_force_detachable_shared_records {
        for sql in [
            "SELECT EXISTS(SELECT 1 FROM content_reports WHERE agent_id = ?1)",
            "SELECT EXISTS(SELECT 1 FROM work_item_delegations WHERE parent_agent_id = ?1 OR child_agent_id = ?1)",
        ] {
            ensure!(!exists(tx, sql, agent_id)?, "shared history requires explicit ownership resolution");
        }
    }
    ensure!(
        !exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM agent_supervisions s
             JOIN agent_identities i ON i.agent_id = s.child_agent_id
             WHERE s.supervisor_agent_id = ?1 AND s.state != 'closed'
               AND i.status != 'deleted')",
            agent_id,
        )?,
        "shared history requires explicit ownership resolution"
    );
    for (table, owners) in unclassified_ownership_schema(tx)? {
        for owner in owners {
            let predicate = if owner == "seed_id" {
                SEED_OWNER.to_owned()
            } else {
                format!("{} = ?1", quoted(&owner))
            };
            ensure!(
                !exists(
                    tx,
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM {} WHERE {predicate})",
                        quoted(&table)
                    ),
                    agent_id
                )?,
                "unclassified deletion ownership in {table}"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MessageWaitAdmissionMode {
    SupervisedFollowUp,
    PeerInvocation,
}

// A target message wait admits the target's request delivery and binds the
// caller's wait Task in one original Queue group. Classify caller vs supervisor
// from the immutable checksum-validated delivery admission evidence and
// consistent typed canonical relations; never infer ownership from display
// identity or a single route field alone.
fn assert_message_wait_receipt_owner_tx(
    tx: &Transaction<'_>,
    purge_agent_id: &str,
    prepared: &super::input_mutation_receipts::PreparedInputMutation,
    receipt: &super::input_mutation_receipts::InputMutationReceipt,
) -> Result<()> {
    use super::input_mutation_receipts::InputMutationFamily;
    use crate::types::{
        AgentCanonicalDurability, AgentCanonicalResolution, AgentIdentityLifecycle, AgentKind,
        AgentLifecycleAttachment, AgentMessageDeliveryOutcome, AgentMessageDeliveryRecord,
        AgentMessageDeliveryRejectionCode, AgentMessageDeliveryState, AgentMessageDerivedGrant,
        AgentMessagePrincipalKind, AgentOwnership, AgentSupervisionState, MessageOrigin, TaskKind,
        TaskRecoverySpec, TaskTargetKind,
    };
    let original = receipt
        .outcome
        .delivery_receipt
        .as_ref()
        .context("shared Queue has no original delivery ACK")?;
    ensure!(
        prepared.family() == InputMutationFamily::Queue
            && receipt.outcome.applied
            && prepared.scopes().len() == 2
            && receipt.outcome.scopes.len() == 2,
        "message wait receipt is not an exact original two-scope Queue transition"
    );
    let is_rejected_admission = match original.outcome {
        AgentMessageDeliveryOutcome::Accepted => {
            ensure!(
                original.state == AgentMessageDeliveryState::Queued
                    && original.message_id.is_some()
                    && original.accepted_at.is_some()
                    && !original.idempotent_replay,
                "message wait receipt is not an exact original accepted Queue admission"
            );
            false
        }
        AgentMessageDeliveryOutcome::Rejected => {
            ensure!(
                original.state == AgentMessageDeliveryState::Rejected
                    && original.rejection_code.is_some()
                    && original.message_id.is_none()
                    && original.accepted_at.is_none()
                    && original.terminal_at.is_some(),
                "message wait rejected receipt is malformed or incomplete"
            );
            true
        }
    };
    let target_scope = prepared
        .scopes()
        .iter()
        .find(|s| s.agent_id == original.target_agent_id)
        .context("message wait ACK omitted target scope")?;
    let caller_scope = prepared
        .scopes()
        .iter()
        .find(|s| s.agent_id != original.target_agent_id)
        .context("message wait ACK omitted caller scope")?;
    ensure!(
        purge_agent_id == target_scope.agent_id || purge_agent_id == caller_scope.agent_id,
        "message wait receipt does not belong to purge agent {purge_agent_id}"
    );
    let purging_target = purge_agent_id == target_scope.agent_id;
    let task_id = original
        .correlation_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .context("original message wait receipt omitted Task correlation")?;

    let caller = identity_tx(tx, &caller_scope.agent_id)
        .context("message wait caller identity is missing")?;
    let target = if purging_target {
        let caller_reincarnated_after_purge = if caller.incarnation
            == caller_scope.identity_incarnation
        {
            false
        } else if caller.incarnation > caller_scope.identity_incarnation {
            let old_task_exists = exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id = ?1)",
                task_id,
            )?;
            let reservation_source: Option<String> =
                if table_exists(tx, "agent_identity_reservations")? {
                    tx.query_row(
                        "SELECT source FROM agent_identity_reservations WHERE agent_id = ?1",
                        [&caller.agent_id],
                        |r| r.get(0),
                    )
                    .optional()?
                } else {
                    None
                };
            let caller_proof_purged = proof_tx(tx, &caller.agent_id)?
                .is_some_and(|p| p.incarnation >= caller_scope.identity_incarnation && p.purged);
            ensure!(
                !old_task_exists
                    && (reservation_source.as_deref() == Some("reincarnation")
                        || caller_proof_purged),
                "message wait caller incarnation differs from original scope group"
            );
            true
        } else {
            bail!("message wait caller incarnation differs from original scope group");
        };
        let _ = caller_reincarnated_after_purge;
        fenced_identity_tx(tx, purge_agent_id, target_scope.identity_incarnation)
            .context("message wait target incarnation differs from original scope group")?
    } else {
        fenced_identity_tx(tx, purge_agent_id, caller_scope.identity_incarnation)
            .context("message wait caller incarnation differs from original scope group")?;
        let target = identity_tx(tx, &target_scope.agent_id)
            .context("message wait target identity is missing")?;
        ensure!(
            target.incarnation == target_scope.identity_incarnation,
            "message wait target incarnation differs from original scope group"
        );
        target
    };

    let admission = &original.lifecycle_snapshot;
    ensure!(
        admission.principal_id.as_deref() == Some(caller.agent_id.as_str()),
        "message wait immutable admission principal does not match caller scope"
    );

    if is_rejected_admission {
        ensure!(
            matches!(
                (admission.principal_kind, admission.route.as_str()),
                (
                    AgentMessagePrincipalKind::SupervisingParent,
                    "supervision_follow_up"
                ) | (AgentMessagePrincipalKind::PeerAgent, "agent_invocation")
            ),
            "message wait immutable admission principal/route ({:?}/{}) is unsupported",
            admission.principal_kind,
            admission.route
        );
        let expected_identity_status = match original.rejection_code {
            Some(
                AgentMessageDeliveryRejectionCode::AgentStopped
                | AgentMessageDeliveryRejectionCode::MessageNotAuthorized
                | AgentMessageDeliveryRejectionCode::MessageChainBudgetExhausted,
            ) => Some(AgentIdentityLifecycle::Active),
            Some(AgentMessageDeliveryRejectionCode::AgentDeleting) => {
                Some(AgentIdentityLifecycle::Deleting)
            }
            Some(AgentMessageDeliveryRejectionCode::AgentDeleted) => {
                Some(AgentIdentityLifecycle::Deleted)
            }
            Some(AgentMessageDeliveryRejectionCode::TargetNotFound) => None,
            _ => bail!("message wait rejected receipt carries unsupported rejection code"),
        };
        ensure!(
            admission.identity_status == expected_identity_status,
            "message wait rejected admission identity status differs from rejection code"
        );
        let empty_keys = super::input_recovery_install::InputMutationInstallKeys::default();
        for scope_expected in [target_scope, caller_scope] {
            let scope_ack = receipt
                .outcome
                .scopes
                .iter()
                .find(|s| &s.scope == scope_expected)
                .context("message wait rejected receipt omitted scope ACK")?;
            ensure!(
                scope_ack.install_keys == empty_keys
                    && scope_ack.audit_events.is_empty()
                    && !scope_ack.notify_memory_index
                    && !scope_ack.notify_scheduler,
                "message wait rejected receipt unexpectedly mutated scope history"
            );
        }

        let payload: String = tx
            .query_row(
                "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id=?1",
                [&original.delivery_id],
                |r| r.get(0),
            )
            .optional()?
            .context("message wait delivery record is missing")?;
        let delivery: AgentMessageDeliveryRecord = serde_json::from_str(&payload)?;
        let frozen_fields = delivery.receipt(original.idempotent_replay);
        let immutable_ok = frozen_fields == *original
            && delivery.target_agent_id == target.agent_id
            && delivery.outcome == AgentMessageDeliveryOutcome::Rejected
            && delivery.state == AgentMessageDeliveryState::Rejected
            && delivery.message_id.is_none()
            && delivery.accepted_at.is_none();
        let incarnation_ok = delivery
            .expected_incarnation
            .is_none_or(|inc| inc == target_scope.identity_incarnation);
        let caller_ok = delivery.caller.caller_agent_id.as_deref()
            == Some(caller.agent_id.as_str())
            && delivery.caller.caller_principal == format!("agent:{}", caller.agent_id)
            && delivery.caller.principal_kind == admission.principal_kind
            && delivery.caller.route == admission.route
            && delivery.routing_context.as_ref().is_none_or(|rc| {
                rc.recipient_agent_id == target.agent_id
                    && rc.sender_agent_id.as_deref() == Some(caller.agent_id.as_str())
            });
        let task_ok = delivery.caller.current_task_id.as_deref() == Some(task_id)
            && matches!(&delivery.caller.origin, MessageOrigin::Task { task_id: id } if id == task_id);
        ensure!(
            immutable_ok && incarnation_ok && caller_ok && task_ok,
            "message wait rejected delivery differs from its original ACK: immutable={}, incarnation={}, caller={}, task={}",
            immutable_ok,
            incarnation_ok,
            caller_ok,
            task_ok
        );

        let caller_task_row: Option<(String, Option<String>, String, String, String)> = tx
            .query_row(
                "SELECT owner_agent_id,child_agent_id,kind,status,payload_json FROM tasks WHERE task_id=?1",
                [task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let caller_history_purged = caller.incarnation > caller_scope.identity_incarnation
            || (matches!(
                caller.status,
                AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
            ) && proof_tx(tx, &caller.agent_id)?.is_some_and(|p| {
                p.incarnation == caller_scope.identity_incarnation && (p.purge_started || p.purged)
            }));
        if let Some((owner, _linked_child, kind, status, payload)) = caller_task_row {
            let task = super::repositories::decode_task_payload(&payload)?;
            ensure!(
                task.id == task_id
                    && task.agent_id == caller.agent_id
                    && owner == task.agent_id
                    && task.kind == TaskKind::AgentMessageWait
                    && task.kind.as_str() == kind
                    && serde_json::to_value(&task.status)?.as_str() == Some(status.as_str()),
                "message wait Task ownership or kind differs from original ACK"
            );
            ensure!(
                super::repositories::is_terminal_task_status(&task.status),
                "message wait Task is not terminal"
            );
            let typed_target_ok = task.target().is_none_or(|target_ref| {
                target_ref.kind == TaskTargetKind::AgentMessageWait
                    && target_ref.agent_id == target.agent_id
                    && target_ref
                        .incarnation
                        .is_none_or(|inc| inc == target_scope.identity_incarnation)
            });
            let detail_ok = task.detail.as_ref().is_none_or(|detail| {
                detail
                    .get("target_agent_id")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|id| id == target.agent_id)
                    && detail
                        .get("target_identity_incarnation")
                        .and_then(serde_json::Value::as_u64)
                        .is_none_or(|inc| inc == target_scope.identity_incarnation)
                    && detail
                        .get("request_delivery_id")
                        .and_then(serde_json::Value::as_str)
                        != Some(original.delivery_id.as_str())
            });
            let recovery_ok = match &task.recovery {
                Some(TaskRecoverySpec::AgentMessageWait {
                    target_agent_id,
                    delivery_id,
                    requester_incarnation,
                    ..
                }) => {
                    target_agent_id == &target.agent_id
                        && delivery_id.as_deref() != Some(original.delivery_id.as_str())
                        && requester_incarnation
                            .is_none_or(|inc| inc == caller_scope.identity_incarnation)
                }
                None => true,
                Some(_) => false,
            };
            ensure!(
                typed_target_ok && detail_ok && recovery_ok,
                "canonical terminal message wait Task conflicts with rejected delivery ACK"
            );
        } else {
            ensure!(caller_history_purged, "message wait Task record is missing");
        }
        if table_exists(tx, "dispatch_memory_auto_commands")? {
            ensure!(
                !exists(
                    tx,
                    "SELECT EXISTS(SELECT 1 FROM dispatch_memory_auto_commands WHERE command_nonce=?1)",
                    prepared.command_nonce()
                )?,
                "message wait receipt unexpectedly owns automatic command history"
            );
        }
        return Ok(());
    }

    // Classify from immutable admission evidence captured in the checksum-validated
    // receipt rather than current display identity or a single route field.
    ensure!(
        admission.identity_status == Some(AgentIdentityLifecycle::Active),
        "message wait immutable admission did not observe an active target identity"
    );
    let mode = match (admission.principal_kind, admission.route.as_str()) {
        (AgentMessagePrincipalKind::SupervisingParent, "supervision_follow_up") => {
            ensure!(
                admission.derived_grant.is_none() && admission.message_policy_revision.is_some(),
                "supervised message wait immutable admission evidence is invalid"
            );
            MessageWaitAdmissionMode::SupervisedFollowUp
        }
        (AgentMessagePrincipalKind::PeerAgent, "agent_invocation") => {
            let valid_grant = match admission.derived_grant {
                Some(
                    AgentMessageDerivedGrant::LocalPeerInvocation
                    | AgentMessageDerivedGrant::PersistentIndependentPeerInvocation,
                ) => admission.matched_rule_index.is_none(),
                Some(_) => false,
                None => admission.message_policy_revision.is_some(),
            };
            ensure!(
                valid_grant,
                "peer message wait immutable admission lacks valid grant or policy evidence"
            );
            MessageWaitAdmissionMode::PeerInvocation
        }
        _ => bail!(
            "message wait immutable admission principal/route ({:?}/{}) is unsupported",
            admission.principal_kind,
            admission.route
        ),
    };

    let relations =
        super::agent_relations::canonical_relations_from_connection(tx, &target.agent_id)?
            .context("message wait target has no canonical relations")?;
    ensure!(
        relations.resolution == AgentCanonicalResolution::Resolved,
        "message wait target canonical relations are unresolved ({:?})",
        relations.resolution
    );
    match mode {
        MessageWaitAdmissionMode::SupervisedFollowUp => {
            ensure!(
                target.kind == AgentKind::Child
                    && target.ownership() == AgentOwnership::ParentSupervised
                    && target.parent_agent_id.as_deref() == Some(caller.agent_id.as_str())
                    && target.delegated_from_task_id.is_some()
                    && relations.lifecycle_attachment.as_ref().is_some_and(|a| {
                        a.attachment == AgentLifecycleAttachment::SupervisionAttached
                    })
                    && relations.lineage.as_ref().is_some_and(|l| {
                        l.child_agent_id == target.agent_id && l.parent_agent_id == caller.agent_id
                    })
                    && relations.supervision.as_ref().is_some_and(|s| {
                        s.child_agent_id == target.agent_id
                            && s.supervisor_agent_id == caller.agent_id
                            && s.delegated_from_task_id == target.delegated_from_task_id
                    }),
                "message wait child lineage differs from the original scope group"
            );
        }
        MessageWaitAdmissionMode::PeerInvocation => {
            let active_supervision_by_caller = relations.supervision.as_ref().is_some_and(|s| {
                s.supervisor_agent_id == caller.agent_id
                    && matches!(
                        s.state,
                        AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                    )
            });
            ensure!(
                !active_supervision_by_caller,
                "peer message wait admission conflicts with active supervision by caller"
            );
            let attachment = relations
                .lifecycle_attachment
                .as_ref()
                .context("peer message wait target has no canonical lifecycle attachment")?
                .attachment;
            match attachment {
                AgentLifecycleAttachment::Independent => {
                    ensure!(
                        target.ownership() == AgentOwnership::SelfOwned
                            && target.parent_agent_id.is_none()
                            && target.delegated_from_task_id.is_none()
                            && relations
                                .supervision
                                .as_ref()
                                .is_none_or(|s| s.state == AgentSupervisionState::Closed),
                        "independent peer message wait target ownership or supervision is inconsistent"
                    );
                    if admission.derived_grant
                        == Some(AgentMessageDerivedGrant::PersistentIndependentPeerInvocation)
                    {
                        ensure!(
                            relations.durability.as_ref().is_some_and(|d| {
                                d.durability == AgentCanonicalDurability::Persistent
                            }),
                            "persistent peer message wait derived grant conflicts with target durability"
                        );
                    }
                }
                AgentLifecycleAttachment::SupervisionAttached => {
                    ensure!(
                        matches!(
                            admission.derived_grant,
                            None | Some(AgentMessageDerivedGrant::LocalPeerInvocation)
                        ),
                        "peer message wait derived grant is invalid for supervision-attached target"
                    );
                    ensure!(
                        target.kind == AgentKind::Child
                            && target.ownership() == AgentOwnership::ParentSupervised
                            && target.parent_agent_id.is_some()
                            && target.parent_agent_id.as_deref() != Some(caller.agent_id.as_str())
                            && target.delegated_from_task_id.is_some()
                            && relations.lineage.as_ref().is_some_and(|l| {
                                l.child_agent_id == target.agent_id
                                    && Some(l.parent_agent_id.as_str())
                                        == target.parent_agent_id.as_deref()
                            })
                            && relations.supervision.as_ref().is_some_and(|s| {
                                s.child_agent_id == target.agent_id
                                    && Some(s.supervisor_agent_id.as_str())
                                        == target.parent_agent_id.as_deref()
                                    && s.supervisor_agent_id != caller.agent_id
                                    && s.delegated_from_task_id == target.delegated_from_task_id
                            }),
                        "supervision-attached peer message wait target lineage or supervision is inconsistent"
                    );
                }
            }
        }
    }

    if !purging_target && mode == MessageWaitAdmissionMode::SupervisedFollowUp {
        ensure!(
            relations
                .supervision
                .as_ref()
                .is_some_and(|s| s.state == AgentSupervisionState::Closed)
                || target.status == AgentRegistryStatus::Deleted,
            "supervised message wait parent cannot purge before supervised child {} closes supervision",
            target.agent_id
        );
    }
    ensure!(
        receipt
            .outcome
            .scopes
            .iter()
            .any(|s| &s.scope == target_scope),
        "message wait receipt omitted target ACK"
    );
    // The original other-scope ACK changed this exact caller wait Task only.
    let caller_ack = receipt
        .outcome
        .scopes
        .iter()
        .find(|s| &s.scope == caller_scope)
        .context("message wait receipt omitted caller ACK")?;
    let mut expected_keys = super::input_recovery_install::InputMutationInstallKeys::default();
    expected_keys.tasks.insert(task_id.to_owned());
    ensure!(
        caller_ack.install_keys == expected_keys
            && caller_ack.audit_events.is_empty()
            && !caller_ack.notify_memory_index
            && !caller_ack.notify_scheduler,
        "message wait caller ACK includes unrelated history"
    );

    // The frozen scope group and original caller Task ACK bind incarnation.
    // Older delivery rows can omit their compatibility field; an explicit
    // value must agree and the typed Task target below may never be unknown.
    let payload: String = tx
        .query_row(
            "SELECT payload_json FROM agent_message_deliveries WHERE delivery_id=?1",
            [&original.delivery_id],
            |r| r.get(0),
        )
        .optional()?
        .context("message wait delivery record is missing")?;
    let delivery: AgentMessageDeliveryRecord = serde_json::from_str(&payload)?;
    let mut frozen_fields = delivery.receipt(false);
    // State and terminal timestamp can advance after the original admission;
    // every immutable receipt field must retain the exact original value.
    frozen_fields.state = original.state;
    frozen_fields.terminal_at = original.terminal_at;
    let immutable_ok = frozen_fields == *original;
    let incarnation_ok = delivery
        .expected_incarnation
        .is_none_or(|inc| inc == target_scope.identity_incarnation);
    // Target's fence cancels active deliveries to target; when purging caller
    // first while target stays active, target's inbound delivery may still be
    // queued/dispatched or already terminal.
    let terminal_ok = !purging_target || delivery.state.is_terminal();
    let caller_ok = delivery.caller.caller_agent_id.as_deref() == Some(caller.agent_id.as_str())
        && delivery.caller.caller_principal == format!("agent:{}", caller.agent_id)
        && delivery.caller.principal_kind == admission.principal_kind
        && delivery.caller.route == admission.route
        && delivery.routing_context.as_ref().is_none_or(|rc| {
            rc.recipient_agent_id == target.agent_id
                && rc.sender_agent_id.as_deref() == Some(caller.agent_id.as_str())
        });
    let task_ok = delivery.caller.current_task_id.as_deref() == Some(task_id)
        && matches!(&delivery.caller.origin, MessageOrigin::Task { task_id: id } if id == task_id);
    ensure!(
        immutable_ok && incarnation_ok && terminal_ok && caller_ok && task_ok,
        "message wait delivery differs from its original ACK: immutable={}, incarnation={}, terminal={}, caller={}, task={}",
        immutable_ok,
        incarnation_ok,
        terminal_ok,
        caller_ok,
        task_ok
    );

    let caller_task_row: Option<(String, Option<String>, String, String, String)> = tx
        .query_row(
            "SELECT owner_agent_id,child_agent_id,kind,status,payload_json FROM tasks WHERE task_id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let caller_history_purged = caller.incarnation > caller_scope.identity_incarnation
        || (matches!(
            caller.status,
            AgentRegistryStatus::Deleting | AgentRegistryStatus::Deleted
        ) && proof_tx(tx, &caller.agent_id)?.is_some_and(|p| {
            p.incarnation == caller_scope.identity_incarnation && (p.purge_started || p.purged)
        }));
    if let Some((owner, linked_child, kind, status, payload)) = caller_task_row {
        let task = super::repositories::decode_task_payload(&payload)?;
        let target_ref = task
            .target()
            .context("message wait Task has no typed target")?;
        let detail = task
            .detail
            .as_ref()
            .context("message wait Task has no admission binding")?;
        ensure!(
            task.id == task_id
                && task.agent_id == caller.agent_id
                && owner == task.agent_id
                && task.kind == TaskKind::AgentMessageWait
                && task.kind.as_str() == kind
                && serde_json::to_value(&task.status)?.as_str() == Some(status.as_str()),
            "message wait Task ownership or kind differs from original ACK"
        );
        ensure!(
            super::repositories::is_terminal_task_status(&task.status),
            "message wait Task is not terminal"
        );
        let detail_child_id = detail.get("child_agent_id");
        match mode {
            MessageWaitAdmissionMode::SupervisedFollowUp => {
                ensure!(
                    linked_child.as_deref() == Some(target.agent_id.as_str())
                        && detail_child_id.and_then(serde_json::Value::as_str)
                            == Some(target.agent_id.as_str()),
                    "supervised message wait Task child link differs from original target"
                );
            }
            MessageWaitAdmissionMode::PeerInvocation => {
                if target.kind == AgentKind::Child {
                    let detail_child_str = match detail_child_id {
                        None | Some(serde_json::Value::Null) => None,
                        Some(serde_json::Value::String(value)) => Some(value.as_str()),
                        Some(_) => bail!("peer message wait Task child_agent_id is malformed"),
                    };
                    ensure!(
                        linked_child.as_deref() == detail_child_str
                            && detail_child_str.is_none_or(|id| id == target.agent_id),
                        "peer message wait Task child link conflicts with target"
                    );
                } else {
                    ensure!(
                        linked_child.is_none()
                            && matches!(detail_child_id, None | Some(serde_json::Value::Null)),
                        "peer message wait Task for non-child target unexpectedly sets child_agent_id"
                    );
                }
            }
        }
        ensure!(
            detail.get("target").is_some()
                && detail
                    .get("target_agent_id")
                    .is_none_or(|value| value.as_str() == Some(target.agent_id.as_str()))
                && detail
                    .get("target_identity_incarnation")
                    .is_none_or(|value| value.as_u64() == Some(target_scope.identity_incarnation))
                && target_ref.kind == TaskTargetKind::AgentMessageWait
                && target_ref.agent_id == target.agent_id
                && target_ref.incarnation == Some(target_scope.identity_incarnation)
                && detail
                    .get("request_delivery_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(original.delivery_id.as_str())
                && matches!(&task.recovery, Some(TaskRecoverySpec::AgentMessageWait {
                    target_agent_id, delivery_id: Some(delivery_id), requester_incarnation: Some(inc), ..
                }) if target_agent_id == &target.agent_id && delivery_id == &original.delivery_id
                    && *inc == caller_scope.identity_incarnation),
            "canonical terminal message wait Task target or recovery binding differs from original ACK"
        );
    } else {
        ensure!(caller_history_purged, "message wait Task record is missing");
    }
    if table_exists(tx, "dispatch_memory_auto_commands")? {
        ensure!(
            !exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM dispatch_memory_auto_commands WHERE command_nonce=?1)",
                prepared.command_nonce()
            )?,
            "message wait receipt unexpectedly owns automatic command history"
        );
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "agent_deletion_cleanup/message_wait_ownership_tests.rs"]
mod message_wait_ownership_tests;

// No receipt rewrite or per-scope deletion: the accepted child owns the
// complete, checksum-validated original receipt, including its parent scope.
fn assert_child_receipt_owner_tx(
    tx: &Transaction<'_>,
    purge_agent_id: &str,
    nonce: &str,
    descriptor: &str,
) -> Result<()> {
    use super::input_mutation_receipts::{
        lookup_input_mutation_receipt_tx, InputMutationResult, PreparedInputMutation,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::types::{AgentDeletionJob, AgentDeletionMode, AgentKind, TaskKind, TaskTargetKind};

    let prepared: PreparedInputMutation = serde_json::from_str(descriptor)?;
    ensure!(
        prepared.command_nonce() == nonce,
        "receipt nonce differs from descriptor"
    );
    // Reuse normalized-column, descriptor, full outcome and result-digest checks.
    let receipt = lookup_input_mutation_receipt_tx(tx, &prepared)?
        .context("original shared receipt disappeared")?;
    if matches!(
        &receipt.outcome.result,
        InputMutationResult::Task { stop: Some(_), .. }
    ) {
        return readonly_stop::assert_parent_owned_readonly_stop_tx(
            tx,
            purge_agent_id,
            &prepared,
            &receipt,
        );
    }
    if prepared.family() == super::input_mutation_receipts::InputMutationFamily::Retention
        && matches!(
            &receipt.outcome.result,
            InputMutationResult::Retention { .. }
        )
    {
        if table_exists(tx, "dispatch_memory_auto_commands")? {
            ensure!(
                !exists(
                    tx,
                    "SELECT EXISTS(SELECT 1 FROM dispatch_memory_auto_commands WHERE command_nonce=?1)",
                    nonce
                )?,
                "retention receipt unexpectedly owns automatic command history"
            );
        }
        return Ok(());
    }
    if matches!(&receipt.outcome.result, InputMutationResult::Transition) {
        return assert_message_wait_receipt_owner_tx(tx, purge_agent_id, &prepared, &receipt);
    }
    let (parent, child, parent_task_id, admission, terminal) = match &receipt.outcome.result {
        InputMutationResult::ChildTaskTerminal { ack } => {
            let deletion = ack
                .deletion
                .as_ref()
                .context("child terminal ACK has no deletion")?;
            (
                &ack.original.scope,
                InputEvidenceScope {
                    agent_id: deletion.identity.agent_id.clone(),
                    identity_incarnation: deletion.identity.incarnation,
                },
                &ack.original.admitted.key.id,
                None,
                Some((ack, deletion)),
            )
        }
        InputMutationResult::SupervisedInvocationAdmission { ack } => (
            &ack.parent_scope,
            ack.child_scope.clone(),
            &ack.parent_task_id,
            Some(ack),
            None,
        ),
        _ => bail!("shared receipt is not an original supervised child ACK"),
    };
    ensure!(
        // Preserve the parent Task source until the child's complete receipt
        // is purged. Parent-first cleanup must remain fail-closed.
        child.agent_id == purge_agent_id
            && parent.agent_id != child.agent_id
            && prepared.scopes().len() == 2
            && prepared.scopes().contains(parent)
            && prepared.scopes().contains(&child),
        "child receipt is not the exact parent/child group"
    );
    let parent_identity = identity_tx(tx, &parent.agent_id)?;
    let current = fenced_identity_tx(tx, &child.agent_id, child.identity_incarnation)?;
    ensure!(
        parent_identity.incarnation == parent.identity_incarnation
            && current.kind == AgentKind::Child
            && current.parent_agent_id.as_deref() == Some(parent.agent_id.as_str())
            && current.delegated_from_task_id.as_deref() == Some(parent_task_id.as_str()),
        "child receipt lineage differs from the original parent Task"
    );
    if let Some((ack, deletion)) = terminal {
        let raw_job: String = tx.query_row(
            "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id=?1 AND deletion_id=?2",
            params![child.agent_id, deletion.job.deletion_id],
            |row| row.get(0),
        )?;
        let job: AgentDeletionJob = serde_json::from_str(&raw_job)?;
        ensure!(
            job.agent_id == child.agent_id
                && job.deletion_id == deletion.job.deletion_id
                && job.deletion_id == format!("deletion:child-terminal:{}", ack.original.lease_id)
                && job.mode == AgentDeletionMode::Delete
                && deletion.job.mode == AgentDeletionMode::Delete
                && job.expected_identity_revision == deletion.job.expected_identity_revision
                && job.requested_by == deletion.job.requested_by,
            "child terminal receipt does not bind the current deletion job"
        );
    }
    let (owner, linked_child, kind, status, payload): (
        String,
        Option<String>,
        String,
        String,
        String,
    ) = tx.query_row(
        "SELECT owner_agent_id,child_agent_id,kind,status,payload_json FROM tasks WHERE task_id=?1",
        [parent_task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let task = super::repositories::decode_task_payload(&payload)?;
    let target = task
        .target()
        .context("canonical parent terminal Task target is absent or malformed")?;
    let detail = task.detail.as_ref();
    let legacy_incarnation = detail.and_then(|d| d.get("target_identity_incarnation"));
    // An explicit typed target is authoritative; unknown typed incarnation
    // cannot be filled from legacy fields or the child's current identity.
    let target_incarnation = if detail.and_then(|d| d.get("target")).is_some() {
        target.incarnation
    } else {
        legacy_incarnation.and_then(serde_json::Value::as_u64)
    };
    ensure!(
        task.id == *parent_task_id
            && task.agent_id == parent.agent_id
            && owner == task.agent_id
            && task.kind.as_str() == kind
            && serde_json::to_value(&task.status)?.as_str() == Some(status.as_str())
            // Admission binds ActorInvocation without the legacy creation marker.
            // Terminal ACKs retain their existing child-task classification.
            && (task.is_child_agent_task()
                || (admission.is_some() && task.kind == TaskKind::ActorInvocation))
            && super::repositories::is_terminal_task_status(&task.status)
            && linked_child.as_deref() == Some(child.agent_id.as_str())
            && task
                .detail
                .as_ref()
                .and_then(|d| d.get("child_agent_id"))
                .and_then(serde_json::Value::as_str)
                == Some(child.agent_id.as_str())
            && target.kind == TaskTargetKind::ChildAgent
            && target.agent_id == child.agent_id
            && target_incarnation == Some(child.identity_incarnation)
            && legacy_incarnation
                .is_none_or(|value| { value.as_u64() == Some(child.identity_incarnation) }),
        "canonical parent terminal Task differs from the child ACK"
    );
    if let Some(admission) = admission {
        let relations =
            super::agent_relations::canonical_relations_from_connection(tx, &child.agent_id)?
                .context("supervised admission child has no canonical relations")?;
        ensure!(
            current.ownership() == crate::types::AgentOwnership::ParentSupervised
                && relations
                    .lineage
                    .as_ref()
                    .is_some_and(|lineage| lineage.parent_agent_id == parent.agent_id)
                && relations.supervision.as_ref().is_some_and(|supervision| {
                    supervision.supervisor_agent_id == parent.agent_id
                        && supervision.delegated_from_task_id.as_deref()
                            == Some(parent_task_id.as_str())
                }),
            "supervised admission canonical child lineage differs"
        );
        ensure!(
            detail.and_then(|d| d.get("source_message_id"))
                == Some(&serde_json::Value::String(
                    admission.source_message_id.clone()
                ))
                && detail.and_then(|d| d.get("source_turn_id"))
                    == Some(&serde_json::to_value(&admission.source_turn_id)?),
            "canonical parent terminal Task differs from the original admission source"
        );
    }
    // The child terminal producer is not an automatic dispatch writer. Keep
    // the existing automatic-command selector safe for both scope members.
    if table_exists(tx, "dispatch_memory_auto_commands")? {
        ensure!(
            !exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM dispatch_memory_auto_commands WHERE command_nonce=?1)",
                nonce
            )?,
            "child terminal receipt unexpectedly owns automatic command history"
        );
    }
    Ok(())
}

fn precompute_auto_side_mismatches_tx(
    tx: &Transaction<'_>,
) -> Result<std::collections::BTreeSet<String>> {
    let mut mismatched_agents = std::collections::BTreeSet::new();
    if !table_exists(tx, "input_mutation_receipts")?
        || !table_exists(tx, "dispatch_memory_auto_commands")?
    {
        return Ok(mismatched_agents);
    }
    let mut statement = tx.prepare(
        "SELECT DISTINCT json_extract(s.value, '$.agent_id')
         FROM dispatch_memory_auto_commands a
         LEFT JOIN input_mutation_receipts r USING(command_nonce),
              json_each(a.payload_json, '$.base.scopes') s
         WHERE (r.command_nonce IS NULL
            OR json(json_extract(a.payload_json, '$.base.scopes')) IS NOT json(r.scopes_json)
            OR json(json_extract(a.payload_json, '$.final_descriptor.scopes')) IS NOT json(r.scopes_json))
           AND json_type(s.value, '$.agent_id') = 'text'",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        mismatched_agents.insert(row?);
    }
    Ok(mismatched_agents)
}

fn assert_command_ownership_with_auto_cache_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    if !table_exists(tx, "input_mutation_receipts")? {
        return Ok(());
    }
    let candidates = {
        // Every retained row needs validation, even if malformed normalized
        // membership conceals its claimed other-scope Stop owner.
        let mut statement = tx.prepare(&format!(
            "SELECT command_nonce,prepared_json FROM input_mutation_receipts
             WHERE {RECEIPT_MEMBER}
               AND (NOT ({RECEIPT_OWNER})
                 OR EXISTS(SELECT 1 FROM json_each(scopes_json) s
                 WHERE json_type(s.value,'$.agent_id') IS NOT 'text'
                    OR json_extract(s.value,'$.agent_id') != ?1))"
        ))?;
        let rows = statement
            .query_map([agent_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (nonce, descriptor) in candidates {
        assert_child_receipt_owner_tx(tx, agent_id, &nonce, &descriptor)
            .context("shared command history requires explicit ownership resolution")?;
    }
    if table_exists(tx, "dispatch_memory_auto_commands")? {
        let auto_side_mismatch = match precomputed_auto_mismatches {
            Some(mismatched_agents) => mismatched_agents.contains(agent_id),
            None => exists(
                tx,
                "WITH matching_auto AS MATERIALIZED (
                   SELECT command_nonce, payload_json
                   FROM dispatch_memory_auto_commands a
                   WHERE EXISTS(SELECT 1 FROM json_each(a.payload_json,'$.base.scopes') s
                             WHERE json_extract(s.value,'$.agent_id') = ?1)
                 )
                 SELECT EXISTS(SELECT 1 FROM matching_auto a
                   LEFT JOIN input_mutation_receipts r USING(command_nonce)
                   WHERE r.command_nonce IS NULL
                      OR json(json_extract(a.payload_json,'$.base.scopes')) IS NOT json(r.scopes_json)
                      OR json(json_extract(a.payload_json,'$.final_descriptor.scopes')) IS NOT json(r.scopes_json))",
                agent_id,
            )?,
        };
        let receipt_side_mismatch =
            !auto_side_mismatch && exists(tx, AUTO_COMMAND_RECEIPT_SIDE_MISMATCH_SQL, agent_id)?;
        ensure!(
            !auto_side_mismatch && !receipt_side_mismatch,
            "automatic command history has no matching original ownership source"
        );
    }
    Ok(())
}

const AUTO_COMMAND_RECEIPT_SIDE_MISMATCH_SQL: &str = concat!(
    "SELECT EXISTS(SELECT 1 FROM input_mutation_receipts r
       JOIN dispatch_memory_auto_commands a USING(command_nonce)
       WHERE ",
    receipt_member!("r.scopes_json"),
    " AND (json(json_extract(a.payload_json,'$.base.scopes')) IS NOT json(r.scopes_json)
        OR json(json_extract(a.payload_json,'$.final_descriptor.scopes')) IS NOT json(r.scopes_json)))"
);

// Historical IDs in another agent's payload do not own or pin these rows.
// Live invocation consumers resolve the durable identity fence before reading
// private evidence; their cancellation is settled by the normal task protocol.

fn assert_payload_ownership_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    assert_payload_ownership_inner(tx, agent_id).map_err(mark_ownership_assert)
}

fn assert_payload_ownership_inner(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let private = PRIVATE_TABLES.iter().map(|&(table, owner)| {
        let key = match (table, owner) {
            ("agent_states", _) => "id",
            (_, "owner_agent_id") => "agent_id",
            (_, owner) => owner,
        };
        (table, format!("{owner} = ?1"), key)
    });
    let purge_only = PURGE_ONLY_TABLES
        .iter()
        .map(|&(table, predicate)| (table, predicate.to_owned(), "agent_id"));
    for (table, predicate, key) in private.chain(purge_only) {
        if !table_exists(tx, table)? || !columns(tx, table)?.iter().any(|c| c == "payload_json") {
            continue;
        }
        ensure!(
            !exists(
                tx,
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {} WHERE ({predicate})
                 AND json_type(payload_json,'$.{key}') IS NOT NULL
                 AND (json_type(payload_json,'$.{key}') != 'text'
                      OR json_extract(payload_json,'$.{key}') != ?1))",
                    quoted(table)
                ),
                agent_id
            )?,
            "private payload ownership index mismatch in {table}"
        );
    }
    Ok(())
}

fn assert_search_schema_tx(tx: &Transaction<'_>) -> Result<()> {
    assert_search_schema_inner(tx).map_err(mark_ownership_assert)
}

fn assert_search_schema_inner(tx: &Transaction<'_>) -> Result<()> {
    for table in ["memory_documents_fts", "memory_documents_fts_rows"] {
        if !table_exists(tx, table)? {
            continue;
        }
        ensure!(
            table_exists(tx, "memory_documents")?,
            "memory projection has no ownership source"
        );
    }
    Ok(())
}

fn table_exists(tx: &Transaction<'_>, table: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?)
}

fn exists(tx: &Transaction<'_>, sql: &str, agent_id: &str) -> Result<bool> {
    let mut statement = tx.prepare(sql)?;
    // A few ownership integrity checks are deliberately global, with no parameters.
    Ok(if statement.parameter_count() == 0 {
        statement.query_row([], |row| row.get(0))?
    } else {
        statement.query_row([agent_id], |row| row.get(0))?
    })
}

fn payloads<T: DeserializeOwned>(
    tx: &Transaction<'_>,
    table: &str,
    agent_id: &str,
) -> Result<Vec<T>> {
    let mut statement = tx.prepare(&format!(
        "SELECT payload_json FROM {table} WHERE agent_id = ?1"
    ))?;
    let payloads = statement
        .query_map([agent_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    payloads
        .iter()
        .map(|payload| serde_json::from_str(payload).map_err(Into::into))
        .collect()
}

fn proof_key(agent_id: &str) -> String {
    format!("agent_deletion_cleanup:{agent_id}")
}

fn proof_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<CleanupProof>> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [proof_key(agent_id)],
            |row| row.get(0),
        )
        .optional()?;
    payload
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(Into::into)
}

fn write_proof_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    purged: bool,
    now: DateTime<Utc>,
) -> Result<()> {
    write_proof_with_state_tx(tx, agent_id, incarnation, purged, false, now)
}

fn write_proof_with_state_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incarnation: u64,
    purged: bool,
    purge_started: bool,
    now: DateTime<Utc>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO runtime_metadata(key,value,created_at,updated_at) VALUES (?1,?2,?3,?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![
            proof_key(agent_id),
            serde_json::to_string(&CleanupProof {
                incarnation,
                settled: true,
                purged,
                purge_started,
            })?,
            now.to_rfc3339()
        ],
    )?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
