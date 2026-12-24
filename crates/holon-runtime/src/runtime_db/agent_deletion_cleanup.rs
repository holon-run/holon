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
const RECEIPT_OWNER: &str = concat!(
    receipt_member!(),
    " AND NOT COALESCE(json_extract(outcome_json,'$.result.kind')='task'
      AND json_type(outcome_json,'$.result.stop')='object'
      AND json_extract(outcome_json,'$.result.stop.scope.agent_id') != ?1,0)"
);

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
        "episode_key IN (SELECT episode_key FROM provider_recovery_episodes WHERE json_extract(binding_json,'$.agent_id') = ?1)",
    ),
    (
        "provider_recovery_episodes",
        "json_extract(binding_json,'$.agent_id') = ?1",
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
const PURGE_ONLY_TABLES: &[(&str, &str)] = &[
    (
        "source_revision_repair_block_sources",
        "episode_id IN (SELECT episode_id FROM source_revision_repair_blocks WHERE agent_id = ?1)",
    ),
    ("provider_recovery_budget_baselines", "agent_id = ?1"),
    ("provider_recovery_successors", "agent_id = ?1"),
    ("queue_dispatch_order", "agent_id = ?1"),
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
                write_proof_with_state_tx(tx, agent_id, expected_incarnation, true, false, now)?;
                assert_private_history_cleared_tx(tx, agent_id)?;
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
    assert_safe_ownership_tx(&tx, agent_id)?;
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
) -> Result<DeletionPhaseRecoveryCheck> {
    db.with_read(|connection| {
        let tx = connection.transaction()?;
        check_deletion_phase_recovery_tx(&tx, agent_id, phase, mode)
    })
}

fn check_deletion_phase_recovery_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    phase: AgentDeletionPhase,
    mode: crate::types::AgentDeletionMode,
) -> Result<DeletionPhaseRecoveryCheck> {
    if phase <= AgentDeletionPhase::Quiesce {
        if mode == crate::types::AgentDeletionMode::CleanupRepair
            && phase == AgentDeletionPhase::Quiesce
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
                {
                    return Ok(DeletionPhaseRecoveryCheck::ResumeAtIndex {
                        reason: "cleanup repair already has a current same-incarnation purge proof"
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

/// Reincarnation must call this inside its identity replacement writer transaction.
/// A completed legacy job alone is not proof that content was erased.
pub(crate) fn assert_private_history_cleared_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    verify_private_history_proof_tx(tx, agent_id)?;
    assert_private_history_cleared_after_proof_tx(tx, agent_id, None)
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
    )
}

fn assert_private_history_cleared_after_proof_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
        tx,
        agent_id,
        precomputed_auto_mismatches,
        None,
    )
}

fn assert_private_history_cleared_after_proof_with_audit_exclusions_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    precomputed_auto_mismatches: Option<&std::collections::BTreeSet<String>>,
    proven_legacy_repair_audit_ids: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    assert_safe_ownership_with_auto_cache_tx(tx, agent_id, precomputed_auto_mismatches)?;
    assert_search_schema_tx(tx)?;
    for (table, owner) in PRIVATE_TABLES {
        if !table_exists(tx, table)? {
            continue;
        }
        if *table == "audit_events" {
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
    for sql in [
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling'))",
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE agent_id = ?1 AND state != 'completed')",
        "SELECT EXISTS(SELECT 1 FROM timers WHERE agent_id = ?1 AND status IN ('active','paused'))",
        "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active','triggered'))",
        "SELECT EXISTS(SELECT 1 FROM workspace_occupancies WHERE holder_agent_id = ?1 AND released_at IS NULL)",
        "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued','dispatched'))",
    ] {
        ensure!(!exists(tx, sql, agent_id)?, "deletion still has live resources");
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
    assert_safe_ownership_inner(tx, agent_id, true, precomputed_auto_mismatches)
        .map_err(mark_ownership_assert)
}

fn assert_safe_ownership_without_commands_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    assert_safe_ownership_inner(tx, agent_id, false, None).map_err(mark_ownership_assert)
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
    for sql in [
        "SELECT EXISTS(SELECT 1 FROM content_reports WHERE agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM work_item_delegations WHERE parent_agent_id = ?1 OR child_agent_id = ?1)",
        "SELECT EXISTS(SELECT 1 FROM agent_supervisions s
         JOIN agent_identities i ON i.agent_id = s.child_agent_id
         WHERE s.supervisor_agent_id = ?1 AND s.state != 'closed'
           AND i.status != 'deleted')",
    ] {
        ensure!(!exists(tx, sql, agent_id)?, "shared history requires explicit ownership resolution");
    }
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
        AgentMessageDeliveryState, AgentMessageDerivedGrant, AgentMessagePrincipalKind,
        AgentOwnership, AgentSupervisionState, MessageOrigin, TaskKind, TaskRecoverySpec,
        TaskTargetKind,
    };
    let original = receipt
        .outcome
        .delivery_receipt
        .as_ref()
        .context("shared Queue has no original delivery ACK")?;
    ensure!(
        prepared.family() == InputMutationFamily::Queue
            && receipt.outcome.applied
            && original.outcome == AgentMessageDeliveryOutcome::Accepted
            && original.state == AgentMessageDeliveryState::Queued
            && original.message_id.is_some()
            && original.accepted_at.is_some()
            && !original.idempotent_replay
            && prepared.scopes().len() == 2
            && receipt.outcome.scopes.len() == 2,
        "message wait receipt is not an exact original accepted Queue admission"
    );
    ensure!(
        original.target_agent_id == purge_agent_id,
        "message wait receipt targets agent {}, not purge agent {} (caller-first purge blocked)",
        original.target_agent_id,
        purge_agent_id
    );
    let target_scope = prepared
        .scopes()
        .iter()
        .find(|s| s.agent_id == purge_agent_id)
        .context("message wait ACK omitted target scope")?;
    let caller_scope = prepared
        .scopes()
        .iter()
        .find(|s| s.agent_id != purge_agent_id)
        .context("message wait ACK omitted caller scope")?;
    let caller = identity_tx(tx, &caller_scope.agent_id)
        .context("message wait caller identity is missing")?;
    ensure!(
        caller.incarnation == caller_scope.identity_incarnation,
        "message wait caller incarnation differs from original scope group"
    );
    let target = fenced_identity_tx(tx, purge_agent_id, target_scope.identity_incarnation)
        .context("message wait target incarnation differs from original scope group")?;

    // Classify from immutable admission evidence captured in the checksum-validated
    // receipt rather than current display identity or a single route field.
    let admission = &original.lifecycle_snapshot;
    ensure!(
        admission.identity_status == Some(AgentIdentityLifecycle::Active),
        "message wait immutable admission did not observe an active target identity"
    );
    ensure!(
        admission.principal_id.as_deref() == Some(caller.agent_id.as_str()),
        "message wait immutable admission principal does not match caller scope"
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
                Some(AgentMessageDerivedGrant::PersistentIndependentPeerInvocation) => {
                    admission.matched_rule_index.is_none()
                }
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
        super::agent_relations::canonical_relations_from_connection(tx, purge_agent_id)?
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
                        admission.derived_grant.is_none(),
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

    let task_id = original
        .correlation_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .context("original message wait receipt omitted Task correlation")?;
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
    let terminal_ok = delivery.state.is_terminal();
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

    let (owner, linked_child, kind, status, payload): (
        String,
        Option<String>,
        String,
        String,
        String,
    ) = tx
        .query_row(
            "SELECT owner_agent_id,child_agent_id,kind,status,payload_json FROM tasks WHERE task_id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .context("message wait Task record is missing")?;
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
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        domain::execution_protocol::{
            AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
            ExecutionOrigin, ExecutionPriority, ExecutionProtocolState, ExecutionProvenance,
            ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
        },
        runtime_db::{
            evidence::upsert_agent_identity_tx,
            transitions::{
                execution_protocol_repository::load_state_unchecked_tx, persist_state_tx,
            },
        },
        types::{
            AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility, AuditEvent,
            AuthorityClass, BriefKind, BriefRecord, CallbackDeliveryMode, ExternalTriggerStatus,
            MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, TaskKind,
            TaskRecord, TaskStatus,
        },
    };

    fn fixture() -> Result<(tempfile::TempDir, RuntimeDb)> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        for id in ["a", "b"] {
            let identity = AgentIdentityRecord::new(
                id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.transaction(|tx| upsert_agent_identity_tx(tx, &identity))?;
        }
        Ok((dir, db))
    }

    fn fence(db: &RuntimeDb) -> Result<()> {
        let revision = db.transaction(|tx| Ok(identity_tx(tx, "a")?.revision))?;
        db.agent_deletions().begin("a", revision, "test", false)?;
        Ok(())
    }

    fn legacy_fixture(bound: bool) -> Result<(tempfile::TempDir, RuntimeDb)> {
        legacy_fixture_with_work_shadow(bound, false)
    }

    fn legacy_fixture_with_work_shadow(
        bound: bool,
        work_shadow: bool,
    ) -> Result<(tempfile::TempDir, RuntimeDb)> {
        use super::super::{
            evidence::{append_message_tx, upsert_agent_state_tx},
            migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
            repositories::{upsert_task_tx, upsert_timer_tx},
        };
        use crate::types::{TimerRecord, TimerStatus};

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("runtime.sqlite");
        let mut connection = rusqlite::Connection::open(&path)?;
        ensure_migration_table(&connection)?;
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| migration.version <= 89)
        {
            apply_migration(&mut connection, migration)?;
        }
        let a = AgentIdentityRecord::new(
            "a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let tx = connection.transaction()?;
        for agent in ["a", "b"] {
            let mut identity = a.clone();
            identity.agent_id = agent.into();
            if bound || agent == "b" {
                upsert_agent_identity_tx(&tx, &identity)?;
            }
            let mut state = AgentState::new(agent);
            state.status = AgentStatus::Stopped;
            upsert_agent_state_tx(&tx, &state)?;
            if work_shadow {
                let mut work = crate::types::WorkItemRecord::new(
                    agent,
                    format!("legacy work for {agent}"),
                    crate::types::WorkItemState::Completed,
                );
                work.id = format!("legacy-work-{agent}");
                tx.execute(
                    "INSERT INTO work_items
                       (work_item_id,agent_id,state,objective,revision,created_at,updated_at,payload_json)
                     VALUES(?1,?2,'completed',?3,?4,?5,?6,?7)",
                    params![work.id, work.agent_id, work.objective, work.revision,
                        work.created_at.to_rfc3339(), work.updated_at.to_rfc3339(),
                        serde_json::to_string(&work)?],
                )?;
            }
            let mut message = MessageEnvelope::new(
                agent,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: format!("legacy private content of {agent}"),
                },
            );
            message.id = format!("legacy-message-{agent}");
            append_message_tx(&tx, &message)?;
            upsert_task_tx(
                &tx,
                &TaskRecord {
                    id: format!("legacy-task-{agent}"),
                    agent_id: agent.into(),
                    kind: TaskKind::CommandTask,
                    status: TaskStatus::Completed,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    parent_message_id: None,
                    work_item_id: None,
                    summary: Some(format!("legacy private result of {agent}")),
                    detail: None,
                    recovery: None,
                },
            )?;
            upsert_timer_tx(
                &tx,
                &TimerRecord {
                    id: format!("legacy-timer-{agent}"),
                    agent_id: agent.into(),
                    created_at: Utc::now(),
                    paused_remaining_ms: None,
                    schedule_generation: 0,
                    calendar: None,
                    duration_ms: 1000,
                    interval_ms: None,
                    repeat: false,
                    status: TimerStatus::Completed,
                    content: holon_domain::TimerContent::from_legacy_summary(Some(format!(
                        "legacy private timer of {agent}"
                    ))),
                    next_fire_at: None,
                    last_fired_at: None,
                    fire_count: 1,
                },
            )?;
        }
        tx.commit()?;
        if work_shadow {
            for migration in MIGRATIONS
                .iter()
                .filter(|migration| (90..125).contains(&migration.version))
            {
                apply_migration(&mut connection, migration)?;
            }
            let tx = connection.transaction()?;
            for agent in ["a", "b"] {
                tx.execute(
                    "INSERT INTO work_domain_records
                     (agent_id,identity_incarnation,family,record_id,revision,availability)
                     VALUES(?1,1,'wait',?1,1,'pruned')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO work_domain_seed_recovery_current
                     SELECT seed_id,'wait',?1,'original','cancelled',1
                     FROM episode_continuity_seeds WHERE agent_id=?1",
                    [agent],
                )?;
            }
            // The unbound seed was captured above. Its positive work shadow
            // must have a proven owner before the private-key migration.
            if !bound {
                upsert_agent_identity_tx(&tx, &a)?;
            }
            tx.commit()?;
        }
        drop(connection);
        let db = RuntimeDb::open_and_migrate(path, dir.path().join("runtime.lock"))?;
        if !bound && !work_shadow {
            db.transaction(|tx| upsert_agent_identity_tx(tx, &a))?;
        }
        Ok((dir, db))
    }

    fn message(db: &RuntimeDb, agent: &str, id: &str) -> Result<()> {
        let mut message = MessageEnvelope::new(
            agent,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("private content of {agent}"),
            },
        );
        message.id = id.into();
        db.messages().upsert_with_index_changes(
            &message,
            &[super::super::index_outbox::RuntimeIndexChange::for_message(
                &message,
            )],
        )?;
        Ok(())
    }

    fn callback_message(db: &RuntimeDb, agent: &str, trigger_id: &str) -> Result<()> {
        let mut message = MessageEnvelope::new(
            agent,
            MessageKind::CallbackEvent,
            MessageOrigin::Callback {
                descriptor_id: trigger_id.into(),
                source: None,
            },
            AuthorityClass::IntegrationSignal,
            Priority::Normal,
            MessageBody::Text {
                text: format!("private content of {agent}"),
            },
        );
        message.id = format!("callback-message-{agent}");
        db.messages().upsert_with_index_changes(
            &message,
            &[super::super::index_outbox::RuntimeIndexChange::for_message(
                &message,
            )],
        )?;
        Ok(())
    }

    fn history_event(db: &RuntimeDb, agent: &str) -> Result<()> {
        db.append_offline_observation_event(
            agent,
            &AuditEvent::legacy("deletion_history", serde_json::json!({"agent_id": agent})),
        )?;
        Ok(())
    }

    fn attempt(db: &RuntimeDb) -> Result<()> {
        let attempt = ExecutionAttempt {
            input_projection: None,
            attempt_id: "attempt-a".into(),
            agent_id: "a".into(),
            source_message_id: Some("message-a".into()),
            source: ExecutionSource {
                identity: ExecutionSourceIdentity::QueueMessage {
                    message_id: "message-a".into(),
                },
                generation: 1,
            },
            binding: ExecutionBinding::Conversation {
                interaction_id: "interaction-a".into(),
            },
            provenance: ExecutionProvenance {
                origin: ExecutionOrigin::Operator,
                trust: ExecutionTrust::OperatorInstruction,
                priority: ExecutionPriority::Normal,
                correlation_id: None,
                causation_id: None,
            },
            admitted_fences: AdmittedFences {
                source_revision: 1,
                work_item_source_revision: None,
                work_item_generation: None,
                rejoin: None,
                agent_control_revision: 1,
                host_registry_revision: 1,
            },
            state: ExecutionAttemptState::Open,
            run_id: Some("run-a".into()),
            turn_id: Some("turn-open".into()),
            recovery_of_attempt_id: None,
            terminal_outcome_id: None,
            admitted_at: Utc::now().to_rfc3339(),
            terminal_at: None,
        };
        let state = ExecutionProtocolState {
            agent_id: "a".into(),
            attempts: BTreeMap::from([(attempt.attempt_id.clone(), attempt)]),
            work_items: BTreeMap::new(),
            outcomes: BTreeMap::new(),
        };
        db.transaction(|tx| persist_state_tx(tx, &state))
    }

    fn task(
        db: &RuntimeDb,
        agent: &str,
        id: &str,
        detail: Option<serde_json::Value>,
    ) -> Result<()> {
        let now = Utc::now();
        db.tasks().upsert(&TaskRecord {
            id: id.into(),
            agent_id: agent.into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("private result".into()),
            detail,
            recovery: None,
        })?;
        Ok(())
    }

    fn memory(db: &RuntimeDb) -> Result<()> {
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TABLE memory_documents (
                    document_key TEXT PRIMARY KEY, agent_id TEXT NOT NULL, body TEXT NOT NULL);
                 CREATE VIRTUAL TABLE memory_documents_fts USING fts5(document_key UNINDEXED,body);
                 CREATE TABLE memory_documents_fts_rows(document_key TEXT PRIMARY KEY,fts_rowid INTEGER);
                 CREATE TABLE memory_index_pending_sources(document_key TEXT PRIMARY KEY,agent_id TEXT,source_id TEXT);
                 CREATE TABLE memory_index_source_state(document_key TEXT PRIMARY KEY,agent_id TEXT,source_id TEXT);
                 CREATE TABLE memory_index_cursors(agent_id TEXT PRIMARY KEY,last_change_seq INTEGER);
                 CREATE TABLE memory_index_rebuild_jobs(agent_id TEXT PRIMARY KEY,generation TEXT);",
            )?;
            for agent in ["a", "b"] {
                tx.execute("INSERT INTO memory_documents VALUES (?1,?1,'secret body')", [agent])?;
                tx.execute("INSERT INTO memory_documents_fts(document_key,body) VALUES (?1,'secret body')", [agent])?;
                tx.execute("INSERT INTO memory_documents_fts_rows VALUES (?1,1)", [agent])?;
                for table in ["memory_index_pending_sources", "memory_index_source_state"] {
                    tx.execute(&format!("INSERT INTO {table} VALUES (?1,?1,?2)"),
                               params![agent,format!("message-{agent}")])?;
                }
                tx.execute("INSERT INTO memory_index_cursors VALUES (?1,9)", [agent])?;
                tx.execute("INSERT INTO memory_index_rebuild_jobs VALUES (?1,'rebuild')", [agent])?;
            }
            Ok(())
        })
    }

    fn snapshot(db: &RuntimeDb) -> Result<Vec<String>> {
        db.transaction(|tx| {
            let mut result = Vec::new();
            for table in [
                "turn_records",
                "queue_entries",
                "execution_protocol_attempts",
                "execution_protocol_outcomes",
                "conversation_turn_revisions",
                "conversation_source_revisions",
                "external_triggers",
                "messages",
                "wait_conditions",
                "audit_events",
                "runtime_index_outbox",
            ] {
                let value = match table {
                    "conversation_turn_revisions" => "json_object('turn',turn_id,'summary',summary_revision,'detail',detail_revision,'settled',result_settled)",
                    "conversation_source_revisions" => "json_object('source',source_id,'revision',revision)",
                    "audit_events" => "json(data_json)",
                    "runtime_index_outbox" => "json_object('seq',change_seq,'agent',agent_id,'source',source_ref)",
                    _ => "json(payload_json)",
                };
                let mut statement = tx.prepare(&format!("SELECT json_group_array({value}) FROM {table}"))?;
                result.push(statement.query_row([], |row| row.get(0))?);
            }
            Ok(result)
        })
    }

    fn fixed_delete_guards(db: &RuntimeDb) -> Result<Vec<(String, String)>> {
        // INSERT/UPDATE and unrelated triggers must survive too.
        db.transaction(|tx| {
            let mut statement = tx.prepare(
                "SELECT name,sql FROM sqlite_master WHERE type='trigger'
                 ORDER BY name",
            )?;
            let guards = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(guards)
        })
    }

    fn private_rows(db: &RuntimeDb, agent_id: &str) -> Result<Vec<(String, Vec<String>)>> {
        db.transaction(|tx| {
            let mut snapshot = Vec::new();
            for (table, predicate) in private_history_selections_tx(tx)? {
                let mut statement = tx.prepare(&format!(
                    "SELECT * FROM {} WHERE {predicate}",
                    quoted(table)
                ))?;
                let count = statement.column_count();
                let mut rows = statement
                    .query_map([agent_id], |row| {
                        (0..count)
                            .map(|column| row.get::<_, rusqlite::types::Value>(column))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?
                    .map(|row| row.map(|values| format!("{values:?}")))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows.sort();
                snapshot.push((table.to_owned(), rows));
            }
            Ok(snapshot)
        })
    }

    #[test]
    fn receipt_scope_lookup_uses_index_and_preserves_multi_scope_membership() -> Result<()> {
        let connection = rusqlite::Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE input_mutation_receipts(
                command_nonce TEXT PRIMARY KEY,
                scopes_json TEXT NOT NULL,
                outcome_json TEXT NOT NULL
             );",
        )?;
        for (nonce, scopes) in [
            ("single", r#"[{"agent_id":"child"}]"#),
            ("multi", r#"[{"agent_id":"parent"},{"agent_id":"child"}]"#),
            ("unrelated", r#"[{"agent_id":"other"}]"#),
        ] {
            connection.execute(
                "INSERT INTO input_mutation_receipts VALUES(?1,?2,'{}')",
                (nonce, scopes),
            )?;
        }
        connection.execute_batch(RECEIPT_SCOPE_INDEX_SCHEMA)?;
        let sql =
            format!("SELECT command_nonce FROM input_mutation_receipts WHERE {RECEIPT_MEMBER}");
        let mut selected = connection
            .prepare(&sql)?
            .query_map(["child"], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        selected.sort();
        assert_eq!(selected, ["multi", "single"]);
        let plan = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
            .query_map(["missing"], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(plan
            .iter()
            .any(|step| step.contains("idx_input_mutation_receipt_single_agent")));
        assert!(!plan
            .iter()
            .any(|step| step.contains("SCAN input_mutation_receipts")));
        Ok(())
    }

    #[test]
    fn agent_deletion_clears_recent_notifications_and_their_causes() -> Result<()> {
        let (_dir, db) = fixture()?;
        for agent in ["a", "b"] {
            let mut brief = BriefRecord::new(agent, BriefKind::Result, "reply", None, None);
            brief.id = format!("brief-{agent}");
            db.evidence().append_brief(&brief)?;
            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO operator_inbox_recent
                        (principal_id, brief_id, agent_id, priority, created_at)
                     VALUES ('recipient', ?1, ?2, 1, ?3)",
                    params![brief.id, agent, brief.created_at.to_rfc3339()],
                )?;
                tx.execute(
                    "INSERT INTO operator_inbox_causes (principal_id, priority, cause_id, brief_id)
                     VALUES ('recipient', 1, ?1, ?2)",
                    params![format!("input-{agent}"), brief.id],
                )?;
                Ok(())
            })?;
        }

        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;

        db.transaction(|tx| {
            for table in ["operator_inbox_recent", "operator_inbox_causes"] {
                let mut stmt = tx.prepare(&format!("SELECT brief_id FROM {table}"))?;
                let brief_ids = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert_eq!(brief_ids, ["brief-b"], "{table}");
            }
            Ok(())
        })
    }

    #[test]
    fn migrated_schema_has_explicit_deletion_ownership() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let unclassified = db.transaction(unclassified_ownership_schema)?;
        assert!(
            unclassified.is_empty(),
            "unclassified deletion ownership in final schema: {unclassified:?}"
        );
        Ok(())
    }

    #[test]
    fn new_domain_schema_has_explicit_deletion_ownership() {
        // Only the shared cut's counts/digest/observed flags are content-free;
        // its per-agent fixed rows still require private deletion selectors.
        for schema in [
            holon_storage::schema::EPISODE_CONTINUITY_SCHEMA,
            holon_storage::schema::INPUT_EVIDENCE_SCHEMA,
            super::super::work_snapshot::WORK_DOMAIN_SCHEMA,
            holon_storage::schema::TASK_DOMAIN_SCHEMA,
            holon_storage::schema::SCHEDULING_SCHEMA,
            holon_storage::schema::CANONICAL_SCHEDULING_OWNERSHIP_SCHEMA,
            super::super::dispatch_memory::DISPATCH_MEMORY_SCHEMA,
            holon_storage::schema::INPUT_MUTATION_RECEIPT_SCHEMA,
            holon_storage::schema::CURRENT_READ_WRITES_SCHEMA,
            holon_storage::schema::CANONICAL_WORK_OWNERSHIP_SCHEMA,
            holon_storage::schema::COMMAND_TASK_CREATION_SCHEMA,
            holon_storage::schema::TASK_STOP_SCHEMA,
            holon_storage::schema::CONTROL_TRANSITION_SCHEMA,
            holon_storage::schema::INPUT_NATIVE_BIRTH_SCHEMA,
            include_str!("episode_snapshot_task_queries.rs"),
        ] {
            for declaration in schema
                .lines()
                .filter_map(|line| line.trim().strip_prefix("CREATE TABLE "))
            {
                let name = declaration
                    .strip_prefix("IF NOT EXISTS ")
                    .unwrap_or(declaration)
                    .split_whitespace()
                    .next()
                    .unwrap();
                assert!(
                    holon_storage::migrations::RETIRED_SHADOW_QUALIFICATION_TABLES.contains(&name)
                        || PRIVATE_TABLES
                            .iter()
                            .chain(DOMAIN_DEPENDENT_TABLES)
                            .chain(COMMAND_DEPENDENT_TABLES)
                            .any(|(table, _)| *table == name),
                    "unclassified domain table {name}"
                );
            }
        }
    }

    #[test]
    fn scheduling_and_task_prune_tombstones_are_private_history() -> Result<()> {
        let (_dir, db) = fixture()?;
        let domains = [
            ("scheduling_prune_tombstones", "timer"),
            ("task_prune_tombstones", "result_settlement"),
        ];
        db.transaction(|tx| {
            for (table, family) in domains {
                let insert = format!(
                    "INSERT INTO {table}
                     (agent_id, family, record_id, prune_revision)
                     VALUES (?1, ?2, 'shared-id', ?3)"
                );
                tx.execute(&insert, params!["a", family, 7])?;
                tx.execute(&insert, params!["b", family, 9])?;
            }
            tx.execute_batch(
                "INSERT INTO task_prune_tombstones
                    (agent_id,family,record_id,prune_revision,
                     reply_message_id,parent_turn_id)
                 VALUES('a','task','relation-a',7,'private-reply','private-parent'),
                       ('b','task','relation-b',9,'unrelated-reply','unrelated-parent');",
            )?;
            Ok(())
        })?;

        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let before = private_rows(&db, "a")?;
        let archive = export_private_history(&db, "a", 1)?;
        for (table, family) in domains {
            if table == "task_prune_tombstones" {
                let rows = archive["tables"][table].as_array().unwrap();
                assert_eq!(rows.len(), 2);
                assert!(rows.contains(&serde_json::json!({
                    "agent_id": "a", "family": family,
                    "record_id": "shared-id", "prune_revision": 7,
                    "reply_message_id": null, "parent_turn_id": null,
                })));
                assert!(rows.contains(&serde_json::json!({
                    "agent_id": "a", "family": "task",
                    "record_id": "relation-a", "prune_revision": 7,
                    "reply_message_id": "private-reply", "parent_turn_id": "private-parent",
                })));
                continue;
            }
            assert_eq!(
                archive["tables"][table],
                serde_json::json!([{
                    "agent_id": "a",
                    "family": family,
                    "record_id": "shared-id",
                    "prune_revision": 7,
                }])
            );
        }
        assert_eq!(before, private_rows(&db, "a")?);

        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;
        db.transaction(|tx| {
            for (table, family) in domains {
                let remaining: (String, i64) = tx.query_row(
                    &format!(
                        "SELECT agent_id, prune_revision FROM {table}
                              WHERE family = ?1 AND record_id = 'shared-id'"
                    ),
                    [family],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(remaining, ("b".to_owned(), 9));
            }
            let remaining: (String, String) = tx.query_row(
                "SELECT reply_message_id,parent_turn_id FROM task_prune_tombstones
                 WHERE family='task' AND record_id='relation-b'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(
                remaining,
                ("unrelated-reply".into(), "unrelated-parent".into())
            );
            tx.execute(
                "INSERT INTO task_prune_tombstones
                 (agent_id,family,record_id,prune_revision)
                 VALUES('a','task','leftover',7)",
                [],
            )?;
            Ok(())
        })?;
        let error = assert_private_history_cleared(&db, "a").unwrap_err();
        assert!(error
            .to_string()
            .contains("private history remains in task_prune_tombstones"));
        Ok(())
    }

    mod birth_sequence_tests;

    #[test]
    fn legacy_seed_archive_and_purge_clear_bound_and_unbound_domains_without_unsealing(
    ) -> Result<()> {
        for bound in [true, false] {
            let (dir, db) = legacy_fixture_with_work_shadow(bound, true)?;
            db.transaction(|tx| {
                let source: String = tx.query_row(
                    "SELECT source_kind FROM episode_continuity_seeds WHERE agent_id='a'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(
                    source,
                    if bound {
                        "upgrade_identity"
                    } else {
                        "upgrade_unbound"
                    }
                );
                assert!(tx.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, bool>(0))?);
                Ok(())
            })?;
            fence(&db)?;
            settle_execution(&db, "a", 1, Utc::now())?;
            let guards = fixed_delete_guards(&db)?;
            let foreign = private_rows(&db, "b")?;
            let before = snapshot(&db)?;
            let archive = export_private_history(&db, "a", 1)?;
            assert_eq!(before, snapshot(&db)?, "archive must remain read-only");
            let exported = archive["tables"].as_object().unwrap();
            for table in [
                "episode_continuity_seeds",
                "work_items",
                "work_prune_tombstones",
                "messages",
                "tasks",
                "timers",
            ] {
                assert!(!exported[table].as_array().unwrap().is_empty(), "{table}");
            }
            assert!(serde_json::to_string(&archive)?.contains("legacy private content of a"));
            assert!(!serde_json::to_string(&archive)?.contains("legacy private content of b"));
            let counts = db.transaction(|tx| {
                exported
                    .iter()
                    .map(|(table, rows)| {
                        let count: usize = tx.query_row(
                            &format!("SELECT COUNT(*) FROM {}", quoted(table)),
                            [],
                            |row| row.get(0),
                        )?;
                        Ok((table.clone(), count, rows.as_array().unwrap().len()))
                    })
                    .collect::<Result<Vec<_>>>()
            })?;
            purge_private_history(&db, "a", 1, Utc::now())?;
            assert_private_history_cleared(&db, "a")?;
            let inspection = rusqlite::Connection::open(dir.path().join("runtime.sqlite"))?;
            assert!(!inspection
                .prepare("PRAGMA foreign_key_check")?
                .query([])?
                .next()?
                .is_some());
            assert_eq!(guards, fixed_delete_guards(&db)?);
            assert_eq!(foreign, private_rows(&db, "b")?);
            db.transaction(|tx| {
                for (table, before, removed) in &counts {
                    let remaining: usize = tx.query_row(
                        &format!("SELECT COUNT(*) FROM {}", quoted(table)),
                        [],
                        |row| row.get(0),
                    )?;
                    assert_eq!(remaining, before - removed, "{table}");
                }
                // A stale completion proof must not mask a residual tombstone row
                // or let the reincarnation guard admit a replacement.
                tx.execute(
                    "INSERT INTO work_prune_tombstones
                     (agent_id,family,record_id,prune_revision)
                     VALUES('a','wait','residual-tombstone',1)",
                    [],
                )?;
                assert!(assert_private_history_cleared_tx(tx, "a").is_err());
                Ok(())
            })?;
            purge_private_history(&db, "a", 1, Utc::now())?;
            assert_private_history_cleared(&db, "a")?;
        }
        Ok(())
    }

    #[test]
    fn fixed_domain_delete_guards_are_restored_on_purge_failure() -> Result<()> {
        for fault in ["delete", "proof"] {
            let (_dir, db) = legacy_fixture(true)?;
            fence(&db)?;
            settle_execution(&db, "a", 1, Utc::now())?;
            let guards = fixed_delete_guards(&db)?;
            db.transaction(|tx| {
                let event = if fault == "delete" {
                    "BEFORE DELETE ON messages"
                } else {
                    "BEFORE UPDATE ON runtime_metadata WHEN NEW.key='agent_deletion_cleanup:a'"
                };
                tx.execute_batch(&format!(
                    "CREATE TRIGGER reject_domain_purge {event}
                     BEGIN SELECT RAISE(ABORT,'domain-purge-fault'); END;"
                ))?;
                Ok(())
            })?;
            let failure_guards = fixed_delete_guards(&db)?;
            let own = private_rows(&db, "a")?;
            let foreign = private_rows(&db, "b")?;
            let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
            assert!(format!("{error:#}").contains("domain-purge-fault"));
            assert_eq!(failure_guards, fixed_delete_guards(&db)?);
            assert_eq!(own, private_rows(&db, "a")?);
            assert_eq!(foreign, private_rows(&db, "b")?);
            db.transaction(|tx| {
                assert!(!proof_tx(tx, "a")?.unwrap().purged);
                assert!(exists(
                    tx,
                    "SELECT EXISTS(SELECT 1 FROM episode_continuity_seeds WHERE agent_id=?1)",
                    "a"
                )?);
                tx.execute_batch("DROP TRIGGER reject_domain_purge")?;
                Ok(())
            })?;
            purge_private_history(&db, "a", 1, Utc::now())?;
            assert_eq!(guards, fixed_delete_guards(&db)?);
        }
        Ok(())
    }

    #[test]
    fn fixed_domain_delete_guard_schema_drift_rejects_without_partial_purge() -> Result<()> {
        for table in ["scheduling_domain_current", "task_domain_current"] {
            let (_dir, db) = legacy_fixture(true)?;
            fence(&db)?;
            settle_execution(&db, "a", 1, Utc::now())?;
            db.transaction(|tx| {
                tx.execute_batch(&format!(
                    "CREATE TRIGGER future_fixed_delete BEFORE DELETE ON {table}
                     BEGIN SELECT RAISE(ABORT,'unknown-guard'); END;"
                ))?;
                Ok(())
            })?;
            let guards = fixed_delete_guards(&db)?;
            let own = private_rows(&db, "a")?;
            let foreign = private_rows(&db, "b")?;
            let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
            assert!(format!("{error:#}").contains("deletion guard"), "{error:#}");
            assert_eq!(guards, fixed_delete_guards(&db)?, "{table}");
            assert_eq!(own, private_rows(&db, "a")?, "{table}");
            assert_eq!(foreign, private_rows(&db, "b")?, "{table}");
            db.transaction(|tx| {
                assert!(!proof_tx(tx, "a")?.unwrap().purged);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn unknown_seed_content_and_shared_command_history_fail_closed() -> Result<()> {
        for shared in [false, true] {
            let (_dir, db) = legacy_fixture(true)?;
            db.transaction(|tx| {
                if shared {
                    tx.execute(
                        "INSERT INTO input_mutation_receipts VALUES(
                         'shared','queue',1,?1,?1,?2,'now','{}','{}','now',?1)",
                        params![
                            "0".repeat(64),
                            r#"[{"agent_id":"a","identity_incarnation":1},{"agent_id":"b","identity_incarnation":1}]"#,
                        ],
                    )?;
                } else {
                    tx.execute_batch(
                        "CREATE TABLE future_seed_history(seed_id TEXT,body TEXT);
                         INSERT INTO future_seed_history
                         SELECT seed_id,'unknown seed content' FROM episode_continuity_seeds
                         WHERE agent_id='a';",
                    )?;
                }
                Ok(())
            })?;
            fence(&db)?;
            settle_execution(&db, "a", 1, Utc::now())?;
            let guards = fixed_delete_guards(&db)?;
            let before = snapshot(&db)?;
            let expected = if shared {
                "shared command history"
            } else {
                "unclassified deletion ownership in future_seed_history"
            };
            assert!(
                format!("{:#}", export_private_history(&db, "a", 1).unwrap_err())
                    .contains(expected)
            );
            assert!(format!(
                "{:#}",
                purge_private_history(&db, "a", 1, Utc::now()).unwrap_err()
            )
            .contains(expected));
            assert_eq!(guards, fixed_delete_guards(&db)?);
            assert_eq!(before, snapshot(&db)?);
            db.transaction(|tx| {
                assert!(!proof_tx(tx, "a")?.unwrap().purged);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn export_is_read_only_and_contains_only_the_purge_owned_rows() -> Result<()> {
        let (_dir, db) = fixture()?;
        for agent in ["a", "b"] {
            db.external_triggers().ensure_default_for_agent(
                agent,
                CallbackDeliveryMode::WakeHint,
                Utc::now(),
                format!("ingress-{agent}-revoked"),
                format!("old-token-{agent}"),
            )?;
            let (active, revoked) = db.external_triggers().reset_default_for_agent(
                agent,
                CallbackDeliveryMode::WakeHint,
                Utc::now(),
                format!("ingress-{agent}-default"),
                format!("current-token-{agent}"),
            )?;
            assert_eq!(active.status, ExternalTriggerStatus::Active);
            assert_eq!(revoked.unwrap().status, ExternalTriggerStatus::Revoked);
            callback_message(&db, agent, &active.external_trigger_id)?;
            task(&db, agent, &format!("task-{agent}"), None)?;
            db.turn_records()
                .upsert(&TurnRecord::new(agent, format!("turn-{agent}"), 1))?;
            let mut brief = BriefRecord::new(agent, BriefKind::Result, agent, None, None);
            brief.id = format!("brief-{agent}");
            db.evidence().append_brief(&brief)?;
            db.transaction(|tx| {
                super::super::evidence::insert_audit_event_tx(
                    tx,
                    Some(agent),
                    &AuditEvent::legacy(
                        "callback_delivered",
                        serde_json::json!({
                            "agent_id": agent,
                            "external_trigger_id": active.external_trigger_id,
                        }),
                    ),
                )?;
                tx.execute(
                    "INSERT INTO timers(timer_id,agent_id,status,created_at,duration_ms,
                     updated_at,payload_json) VALUES (?1,?1,'completed','now',1,'now','{}')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO timer_wakes(timer_id,message_id,fire_count,status,created_at,updated_at)
                     VALUES (?1,?1,1,'incorporated','now','now')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_failure_notices VALUES (?1,?2)",
                    params![agent, brief.id],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_observations VALUES (?1,?1,'evidence',
                     'now','now',NULL,0,NULL)",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO subagent_cleanup_outbox VALUES (?1,?1,'now','settled','{}','[]')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO workspace_occupancies VALUES (?1,'root','workspace',?1,
                     'read','now','now','{}')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO scheduler_protocol_command_conflict_attempts(
                     partition_kind,partition_key,command_kind,command_identity,
                     canonical_schema_version,existing_payload_hash,incoming_payload_hash,
                     conflict_kind,conflict_code,created_at)
                     VALUES ('agent',?1,'test',?1,1,'old','new','test','test','now')",
                    [agent],
                )?;
                tx.execute(
                    "INSERT INTO current_read_prune_tombstones
                     (agent_id,family,record_id,prune_revision)
                     VALUES (?1,'event',?2,8)",
                    params![agent, format!("pruned-event-{agent}")],
                )?;
                tx.execute(
                    "INSERT INTO input_evidence_prune_tombstones
                     (agent_id,identity_incarnation,family,record_id,prune_revision,related_turn_id)
                     VALUES (?1,1,'transcript',?2,3,?3)",
                    params![agent, format!("pruned-transcript-{agent}"), format!("turn-{agent}")],
                )?;
                tx.execute(
                    "INSERT INTO runtime_sequences (domain,scope_key,last_value)
                     VALUES ('input_evidence_birth',?1,5)",
                    [agent],
                )?;
                Ok(())
            })?;
        }
        memory(&db)?;
        let retained_triggers: Vec<_> = db
            .external_triggers()
            .latest_all()?
            .into_iter()
            .filter(|record| record.target_agent_id == "b")
            .collect();
        fence(&db)?;
        let before = snapshot(&db)?;
        let changes: i64 =
            db.transaction(|tx| Ok(tx.query_row("SELECT total_changes()", [], |row| row.get(0))?))?;
        let archive = export_private_history(&db, "a", 1)?;
        assert_eq!(archive["format"], "holon.agent-private-history.v1");
        assert_eq!(archive["agent_id"], "a");
        assert_eq!(archive["incarnation"], 1);
        let exported = archive["tables"].as_object().unwrap();
        for table in [
            "messages",
            "tasks",
            "memory_documents",
            "memory_documents_fts",
            "memory_documents_fts_rows",
            "timers",
            "audit_events",
        ] {
            assert_eq!(exported[table].as_array().unwrap().len(), 1, "{table}");
        }
        for &(table, _) in DEPENDENT_TABLES {
            assert_eq!(exported[table].as_array().unwrap().len(), 1, "{table}");
        }
        assert_eq!(
            exported["current_read_prune_tombstones"],
            serde_json::json!([{
                "agent_id": "a", "family": "event",
                "record_id": "pruned-event-a", "prune_revision": 8
            }])
        );
        assert_eq!(
            exported["input_evidence_prune_tombstones"],
            serde_json::json!([{
                "agent_id": "a", "identity_incarnation": 1, "family": "transcript",
                "record_id": "pruned-transcript-a", "prune_revision": 3, "related_turn_id": "turn-a"
            }])
        );
        assert_eq!(exported["runtime_sequences"][0]["scope_key"], "a");
        assert!(!exported.contains_key("input_evidence_ownership_audit"));
        for &table in RETAINED_TABLES {
            assert!(!exported.contains_key(table), "{table}");
        }
        assert_eq!(exported["messages"][0]["agent_id"], "a");
        let triggers = exported["external_triggers"].as_array().unwrap();
        assert_eq!(triggers.len(), 2);
        for status in ["active", "revoked"] {
            assert!(triggers
                .iter()
                .any(|row| row["target_agent_id"] == "a" && row["status"] == status));
        }
        assert_eq!(exported["memory_documents_fts"][0]["document_key"], "a");
        assert!(!serde_json::to_string(&archive)?.contains("private content of b"));
        assert!(!serde_json::to_string(&archive)?.contains("current-token-b"));
        assert!(!serde_json::to_string(&archive)?.contains("ingress-b-"));
        assert_eq!(archive, export_private_history(&db, "a", 1)?);
        assert_eq!(before, snapshot(&db)?);
        db.transaction(|tx| {
            let after: i64 = tx.query_row("SELECT total_changes()", [], |row| row.get(0))?;
            assert_eq!(changes, after);
            assert!(proof_tx(tx, "a")?.is_none());
            let original: String = tx.query_row(
                "SELECT payload_json FROM messages WHERE agent_id = 'a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(exported["messages"][0]["payload_json"], original);
            Ok(())
        })?;
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        let after = export_private_history(&db, "a", 1)?;
        for (table, rows) in after["tables"].as_object().unwrap() {
            assert!(rows.as_array().unwrap().is_empty(), "{table}");
        }
        assert_eq!(db.external_triggers().latest_all()?, retained_triggers);
        db.transaction(|tx| {
            assert!(!table_exists(tx, "input_evidence_ownership_audit")?);
            for table in [
                "current_read_prune_tombstones",
                "input_evidence_prune_tombstones",
            ] {
                let owners: String = tx.query_row(
                    &format!("SELECT group_concat(agent_id) FROM {table}"),
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(owners, "b", "{table}");
            }
            for (table, value) in [("messages", "payload_json"), ("audit_events", "data_json")] {
                let payload: String = tx.query_row(
                    &format!("SELECT {value} FROM {table} WHERE agent_id = 'b'"),
                    [],
                    |row| row.get(0),
                )?;
                assert!(payload.contains("ingress-b-default"), "{table}");
            }
            for &(table, predicate) in DEPENDENT_TABLES {
                assert!(
                    exists(
                        tx,
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM {} WHERE {predicate})",
                            quoted(table)
                        ),
                        "b"
                    )?,
                    "{table}"
                );
            }
            Ok(())
        })
    }

    #[test]
    fn external_trigger_ownership_and_unknown_schema_still_fail_closed() -> Result<()> {
        for case in ["payload", "unknown"] {
            let (_dir, db) = fixture()?;
            db.external_triggers().ensure_default_for_agent(
                "a",
                CallbackDeliveryMode::WakeHint,
                Utc::now(),
                "ingress-a".into(),
                "token-a".into(),
            )?;
            db.transaction(|tx| {
                if case == "payload" {
                    tx.execute("UPDATE external_triggers SET payload_json = json_set(payload_json,'$.target_agent_id','b')", [])?;
                } else {
                    tx.execute_batch("CREATE TABLE unclassified_trigger_history(target_agent_id TEXT,external_trigger_id TEXT);
                        INSERT INTO unclassified_trigger_history VALUES ('a','ingress-a');")?;
                }
                Ok(())
            })?;
            fence(&db)?;
            settle_execution(&db, "a", 1, Utc::now())?;
            let before = snapshot(&db)?;
            assert!(export_private_history(&db, "a", 1).is_err());
            assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
            assert_eq!(before, snapshot(&db)?);
        }
        Ok(())
    }

    #[test]
    fn settlement_recovery_gate_is_read_only_and_requires_fenced_current_proof() -> Result<()> {
        for case in [
            "active",
            "missing",
            "unsettled",
            "stale",
            "open",
            "settled",
            "purged",
        ] {
            let (_dir, db) = fixture()?;
            db.turn_records()
                .upsert(&TurnRecord::new("a", "turn-a", 1))?;
            if case != "active" {
                fence(&db)?;
                if case != "missing" {
                    settle_execution(&db, "a", 1, Utc::now())?;
                }
            }
            db.transaction(|tx| {
                match case {
                    "unsettled" | "stale" => {
                        let (key, value) = if case == "unsettled" {
                            ("$.settled", "false")
                        } else {
                            ("$.incarnation", "2")
                        };
                        tx.execute(
                            "UPDATE runtime_metadata SET value = json_set(value,?2,json(?3))
                             WHERE key = ?1",
                            params![proof_key("a"), key, value],
                        )?;
                    }
                    "open" => {
                        tx.execute(
                            "UPDATE turn_records SET terminal_kind = NULL WHERE agent_id = 'a'",
                            [],
                        )?;
                    }
                    _ => {}
                }
                Ok(())
            })?;
            if case == "purged" {
                purge_private_history(&db, "a", 1, Utc::now())?;
            }
            let checkpoint = || -> Result<_> {
                let history = snapshot(&db)?;
                db.transaction(|tx| {
                    let proof = proof_tx(tx, "a")?.map(serde_json::to_value).transpose()?;
                    let changes: i64 =
                        tx.query_row("SELECT total_changes()", [], |row| row.get(0))?;
                    Ok((history.clone(), proof, changes))
                })
            };
            let before = checkpoint()?;
            let result = assert_execution_settled(&db, "a");
            assert_eq!(
                result.is_ok(),
                matches!(case, "settled" | "purged"),
                "{case}"
            );
            if case == "open" {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("unsettled deletion execution in turn_records"));
            }
            assert_eq!(before, checkpoint()?, "{case}");
        }
        Ok(())
    }

    #[test]
    fn export_fences_identity_and_refuses_unknown_or_disagreeing_ownership() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "message-a")?;
        assert!(export_private_history(&db, "a", 1).is_err());
        fence(&db)?;
        assert!(export_private_history(&db, "a", 2).is_err());
        assert!(export_private_history(&db, "missing", 1).is_err());
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','b')
                 WHERE agent_id = 'a'",
                [],
            )?;
            Ok(())
        })?;
        assert!(export_private_history(&db, "a", 1)
            .unwrap_err()
            .to_string()
            .contains("ownership index mismatch"));
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','a')
                 WHERE agent_id = 'a'",
                [],
            )?;
            tx.execute_batch(
                "CREATE TABLE unclassified_archive_history(agent_id TEXT,payload TEXT);
                 INSERT INTO unclassified_archive_history VALUES ('a','private');",
            )?;
            Ok(())
        })?;
        assert!(export_private_history(&db, "a", 1)
            .unwrap_err()
            .to_string()
            .contains("unclassified deletion ownership"));
        Ok(())
    }

    #[test]
    fn export_preserves_sqlite_cell_types_and_rejects_non_finite_numbers() -> Result<()> {
        let (_dir, db) = fixture()?;
        memory(&db)?;
        fence(&db)?;
        db.transaction(|tx| {
            tx.execute_batch(
                "ALTER TABLE memory_documents ADD COLUMN blob_value BLOB;
                 ALTER TABLE memory_documents ADD COLUMN integer_value INTEGER;
                 ALTER TABLE memory_documents ADD COLUMN real_value REAL;
                 ALTER TABLE memory_documents ADD COLUMN null_value TEXT;
                 UPDATE memory_documents SET blob_value = x'00ff',
                    integer_value = 9223372036854775807,real_value = 1.25 WHERE agent_id = 'a';",
            )?;
            Ok(())
        })?;
        let archive = export_private_history(&db, "a", 1)?;
        let row = &archive["tables"]["memory_documents"][0];
        assert_eq!(
            row["blob_value"],
            serde_json::json!({"$sqlite_blob":[0,255]})
        );
        assert_eq!(row["integer_value"], serde_json::json!(i64::MAX));
        assert_eq!(row["real_value"], serde_json::json!(1.25));
        assert!(row["null_value"].is_null());
        db.transaction(|tx| {
            tx.execute(
                "UPDATE memory_documents SET real_value = ?1 WHERE agent_id = 'a'",
                [f64::INFINITY],
            )?;
            Ok(())
        })?;
        assert!(export_private_history(&db, "a", 1)
            .unwrap_err()
            .to_string()
            .contains("non-finite SQLite number"));
        Ok(())
    }

    #[test]
    fn settlement_is_terminal_safe_typed_and_idempotent() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "message-a")?;
        attempt(&db)?;
        let mut completed = TurnRecord::new("a", "turn-completed", 1);
        completed.terminal = Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: None,
            no_brief_reason: None,
            completed_at: Utc::now(),
            duration_ms: 15,
        });
        db.turn_records().upsert(&completed)?;
        db.turn_records()
            .upsert(&TurnRecord::new("a", "turn-open", 2))?;
        db.turn_records()
            .upsert(&TurnRecord::new("a", "turn-brief", 3))?;
        let mut brief = BriefRecord::new("a", BriefKind::Result, "existing result", None, None);
        brief.turn_id = Some("turn-brief".into());
        brief.turn_index = Some(3);
        db.evidence().append_brief(&brief)?;
        for (n, status) in [
            QueueEntryStatus::Queued,
            QueueEntryStatus::Dequeued,
            QueueEntryStatus::Interrupted,
            QueueEntryStatus::Processed,
            QueueEntryStatus::Aborted,
            QueueEntryStatus::Quarantined,
        ]
        .into_iter()
        .enumerate()
        {
            let now = Utc::now();
            db.queue_entries().upsert(&QueueEntryRecord {
                message_id: format!("queue-{n}"),
                agent_id: "a".into(),
                priority: Priority::Normal,
                status,
                created_at: now,
                updated_at: now,
            })?;
        }
        fence(&db)?;
        let mut job = db.agent_deletions().latest_for_agent("a")?.unwrap();
        job.mode = crate::types::AgentDeletionMode::ParentCleanup;
        db.agent_deletions().update(&job)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            let turns = payloads::<TurnRecord>(tx, "turn_records", "a")?;
            assert_eq!(
                turns
                    .iter()
                    .find(|t| t.turn_id == "turn-completed")
                    .unwrap(),
                &completed
            );
            let terminal = turns
                .iter()
                .find(|t| t.turn_id == "turn-open")
                .unwrap()
                .terminal
                .as_ref()
                .unwrap();
            assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
            assert_eq!(
                terminal.no_brief_reason,
                Some(TurnNoBriefReason::Interrupted)
            );
            assert!(turns
                .iter()
                .find(|t| t.turn_id == "turn-brief")
                .unwrap()
                .terminal
                .as_ref()
                .unwrap()
                .no_brief_reason
                .is_none());
            let queues = payloads::<QueueEntryRecord>(tx, "queue_entries", "a")?;
            assert_eq!(
                queues
                    .iter()
                    .filter(|q| q.status == QueueEntryStatus::Aborted)
                    .count(),
                4
            );
            assert_eq!(
                load_state_unchecked_tx(tx, "a")?.attempts["attempt-a"].state,
                ExecutionAttemptState::Interrupted
            );
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM conversation_turn_revisions
                      WHERE agent_id = ?1 AND turn_id = 'turn-open' AND result_settled = 1)",
                "a"
            )?);
            Ok(())
        })?;
        let before = snapshot(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        assert_eq!(snapshot(&db)?, before);
        Ok(())
    }

    #[test]
    fn settlement_failure_rolls_back_wait_operation_attempt_turn_and_proof() -> Result<()> {
        let (_dir, db) = fixture()?;
        attempt(&db)?;
        db.turn_records()
            .upsert(&TurnRecord::new("a", "turn-open", 1))?;
        let now = Utc::now();
        db.wait_conditions().upsert(&WaitConditionRecord {
            id: "rollback-wait".into(),
            agent_id: "a".into(),
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: crate::types::WaitConditionKind::External,
            source: None,
            subject_ref: None,
            waiting_for: "external".into(),
            wake_sources: Vec::new(),
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: Some("turn-open".into()),
            trigger_message_id: None,
            triggered_at: None,
        })?;
        fence(&db)?;
        let before = snapshot(&db)?;
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_settlement BEFORE UPDATE ON turn_records
                              BEGIN SELECT RAISE(ABORT,'injected settlement failure'); END;",
            )?;
            Ok(())
        })?;
        let error = settle_execution(&db, "a", 1, Utc::now()).unwrap_err();
        assert!(format!("{error:#}").contains("injected settlement failure"));
        assert_eq!(snapshot(&db)?, before);
        db.transaction(|tx| {
            assert!(proof_tx(tx, "a")?.is_none());
            Ok(())
        })
    }

    #[test]
    fn purge_clears_private_sources_and_shared_projections_by_owner() -> Result<()> {
        let (_dir, db) = fixture()?;
        for agent in ["a", "b"] {
            message(&db, agent, &format!("message-{agent}"))?;
            task(&db, agent, &format!("task-{agent}"), None)?;
            history_event(&db, agent)?;
        }
        memory(&db)?;
        let foreign_before = private_rows(&db, "b")?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_eq!(private_rows(&db, "b")?, foreign_before);
        db.transaction(|tx| {
            assert_private_history_cleared_tx(tx, "a")?;
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
                "b"
            )?);
            assert_eq!(identity_tx(tx, "a")?.incarnation, 1);
            for table in ["memory_documents_fts", "memory_documents_fts_rows"] {
                let count: i64 =
                    tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })?;
                assert_eq!(count, 1);
                assert!(exists(
                    tx,
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE document_key = ?1)"),
                    "b"
                )?);
            }
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM runtime_index_outbox WHERE agent_id = ?1)",
                "b"
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
                "b"
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1)",
                "b"
            )?);
            let proof: String = tx.query_row(
                "SELECT value FROM runtime_metadata WHERE key = ?1",
                [proof_key("a")],
                |row| row.get(0),
            )?;
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&proof)?,
                serde_json::json!({"incarnation":1,"settled":true,"purged":true})
            );
            Ok(())
        })?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        settle_execution(&db, "a", 1, Utc::now())
    }

    #[test]
    fn retained_usage_ledger_rows_do_not_block_agent_deletion() -> Result<()> {
        use holon_storage::usage::{UsageAttemptOutcome, UsageAttemptRecord};

        let (_dir, db) = fixture()?;
        db.append_usage_attempts(&[UsageAttemptRecord {
            attempt_id: "attempt-a".into(),
            agent_id: "a".into(),
            turn_id: Some("turn-a".into()),
            work_item_id: None,
            task_id: None,
            round_index: Some(0),
            attempt_index: 1,
            started_at: Utc::now(),
            provider: "opencode-go".into(),
            endpoint: "default".into(),
            model_id: "kimi-k2".into(),
            model_ref: "opencode-go@default/kimi-k2".into(),
            transport: None,
            service_tier: None,
            outcome: UsageAttemptOutcome::FailedTerminal,
            failure_category: Some("server_error".into()),
            token_usage: None,
            trace_id: None,
            span_id: None,
        }])?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            assert_private_history_cleared_tx(tx, "a")?;
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM usage_attempts WHERE agent_id = ?1)",
                "a"
            )?);
            Ok(())
        })
    }

    #[test]
    fn purge_fault_rolls_back_sources_fts_and_proof() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "message-a")?;
        history_event(&db, "a")?;
        memory(&db)?;
        db.turn_records()
            .upsert(&TurnRecord::new("a", "operation-turn", 1))?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        let before = private_rows(&db, "a")?;
        db.transaction(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_purge BEFORE DELETE ON messages
                              BEGIN SELECT RAISE(ABORT,'injected purge failure'); END;",
            )?;
            Ok(())
        })?;
        let error = purge_private_history(&db, "a", 1, Utc::now()).unwrap_err();
        assert!(format!("{error:#}").contains("injected purge failure"));
        assert_eq!(private_rows(&db, "a")?, before);
        db.transaction(|tx| {
            assert!(!proof_tx(tx, "a")?.unwrap().purged);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id = ?1)",
                "a"
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
                "a"
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM memory_documents WHERE agent_id = ?1)",
                "a"
            )?);
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM memory_documents_fts WHERE document_key = ?1)",
                "a"
            )?);
            Ok(())
        })
    }

    #[test]
    fn deletion_ignores_dropped_or_residual_history_ack_storage() -> Result<()> {
        for retain_legacy_table in [false, true] {
            let (dir, db) = fixture()?;
            db.connection()?.execute_batch(
                "CREATE TABLE event_history_acks (
                   agent_id TEXT NOT NULL,
                   identity_incarnation INTEGER NOT NULL CHECK(identity_incarnation > 0),
                   audit_event_id TEXT NOT NULL CHECK(length(CAST(audit_event_id AS BLOB)) > 0),
                   event_seq INTEGER NOT NULL CHECK(event_seq > 0),
                   content_digest TEXT NOT NULL CHECK(length(content_digest) = 64),
                   PRIMARY KEY(agent_id, identity_incarnation, audit_event_id));
                 CREATE INDEX event_history_ack_address ON event_history_acks(audit_event_id);
                 INSERT INTO event_history_acks VALUES
                   ('a', 1, 'retired-ack', 1, hex(zeroblob(32)));
                 CREATE TRIGGER retired_ack_insert BEFORE INSERT ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK insert'); END;
                 CREATE TRIGGER retired_ack_update BEFORE UPDATE ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK update'); END;
                 CREATE TRIGGER retired_ack_delete BEFORE DELETE ON event_history_acks
                   BEGIN SELECT RAISE(ABORT, 'retired history ACK delete'); END;",
            )?;
            if !retain_legacy_table {
                db.connection()?
                    .execute_batch("DROP TABLE event_history_acks;")?;
            }
            drop(db);

            let db = RuntimeDb::open_and_migrate(
                dir.path().join("runtime.sqlite"),
                dir.path().join("runtime.lock"),
            )?;
            history_event(&db, "a")?;
            fence(&db)?;
            let job = db.agent_deletions().latest_for_agent("a")?.unwrap();
            settle_execution(&db, "a", 1, Utc::now())?;
            handoff::transfer_fixture(&db, &job)?;
            purge_private_history(&db, "a", 1, Utc::now())?;
            assert_private_history_cleared(&db, "a")?;

            message(&db, "a", "late-private-residue")?;
            assert!(assert_private_history_cleared(&db, "a").is_err());
            assert!(db.agent_deletions().finalize(&job).is_err());
            purge_private_history(&db, "a", 1, Utc::now())?;
            let (deleted, _) = db.agent_deletions().finalize(&job)?;
            assert_eq!(deleted.status, AgentRegistryStatus::Deleted);
            assert_private_history_cleared(&db, "a")?;
            if retain_legacy_table {
                let count: usize = db.connection()?.query_row(
                    "SELECT COUNT(*) FROM event_history_acks",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(count, 1, "retired ACK rows must remain untouched");
            } else {
                let count: usize = db.connection()?.query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE name IN ('event_history_acks', 'event_history_ack_address')",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(count, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn foreign_history_is_preserved_without_pinning_private_rows() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "message-a")?;
        task(&db, "a", "task-a", None)?;
        task(
            &db,
            "b",
            "task-b",
            Some(serde_json::json!({
                "result_consumer":{"task_id":"task-a"},
                "source_message_id":"message-a",
                "nested":{"unknown_reference":"message-a"}
            })),
        )?;
        callback_message(&db, "b", "message-a")?;
        db.transaction(|tx| {
            // A malformed historical tool payload must not even be parsed by deletion.
            tx.execute(
                "INSERT INTO tool_executions(evidence_id,agent_id,created_at,kind,payload_json)
                VALUES ('foreign-tool','b','now','Inspect','not-json')",
                [],
            )?;
            super::super::evidence::insert_audit_event_tx(
                tx,
                Some("b"),
                &AuditEvent::legacy(
                    "historical_reference",
                    serde_json::json!({"task_id":"task-a"}),
                ),
            )?;
            Ok(())
        })?;
        let foreign = db.tasks().latest("task-b")?.unwrap();
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        export_private_history(&db, "a", 1)?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert!(db.tasks().latest("task-a")?.is_none());
        assert_eq!(db.tasks().latest("task-b")?, Some(foreign));
        db.with_read(|connection| {
            let tool: String = connection.query_row(
                "SELECT payload_json FROM tool_executions WHERE evidence_id='foreign-tool'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(tool, "not-json");
            Ok(())
        })
    }

    #[test]
    fn active_or_replacement_incarnation_cannot_be_cleaned() -> Result<()> {
        let (_dir, db) = fixture()?;
        assert!(settle_execution(&db, "a", 1, Utc::now()).is_err());
        assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
        fence(&db)?;
        assert!(settle_execution(&db, "a", 2, Utc::now()).is_err());
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            let mut identity = identity_tx(tx, "a")?;
            identity.incarnation = 2;
            identity.status = AgentRegistryStatus::Active;
            tx.execute(
                "UPDATE agent_identities SET status = 'active',payload_json = ?1
                        WHERE agent_id = 'a'",
                [serde_json::to_string(&identity)?],
            )?;
            Ok(())
        })?;
        message(&db, "a", "replacement-message")?;
        for incarnation in [1, 2] {
            assert!(settle_execution(&db, "a", incarnation, Utc::now()).is_err());
            assert!(purge_private_history(&db, "a", incarnation, Utc::now()).is_err());
        }
        assert!(db
            .transaction(|tx| assert_private_history_cleared_tx(tx, "a"))
            .is_err());
        Ok(())
    }

    #[test]
    fn completed_legacy_job_and_late_history_are_not_cleanup_proof() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "old-message")?;
        fence(&db)?;
        let mut job = db.agent_deletions().latest_for_agent("a")?.unwrap();
        // Persist the pre-proof terminal shape directly: new finalization
        // correctly refuses to manufacture this legacy residue.
        job.status = crate::types::AgentDeletionStatus::Completed;
        job.phase = crate::types::AgentDeletionPhase::Finalize;
        job.completed_at = Some(Utc::now());
        job.updated_at = job.completed_at.unwrap();
        db.agent_deletions().update(&job)?;
        let before = snapshot(&db)?;
        assert!(assert_private_history_cleared(&db, "a").is_err());
        assert_eq!(before, snapshot(&db)?);
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        assert_private_history_cleared(&db, "a")?;
        message(&db, "a", "late-stale-message")?;
        let before = snapshot(&db)?;
        assert!(assert_private_history_cleared(&db, "a").is_err());
        assert_eq!(before, snapshot(&db)?);
        Ok(())
    }

    #[test]
    fn unknown_owner_schema_fails_closed() -> Result<()> {
        let (_dir, db) = fixture()?;
        db.transaction(|tx| {
            tx.execute_batch("CREATE TABLE future_private_history(agent_id TEXT,body TEXT);
                              INSERT INTO future_private_history VALUES ('a','unknown private body');
                              INSERT INTO future_private_history VALUES ('b','other body');")?;
            Ok(())
        })?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        assert!(purge_private_history(&db, "a", 1, Utc::now())
            .unwrap_err()
            .to_string()
            .contains("unclassified deletion ownership"));
        db.transaction(|tx| {
            let count: i64 =
                tx.query_row("SELECT COUNT(*) FROM future_private_history", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(count, 2);
            Ok(())
        })
    }

    #[test]
    fn legacy_activation_and_result_claim_settle_without_rewriting_terminal_evidence() -> Result<()>
    {
        let (_dir, db) = fixture()?;
        let now = Utc::now();
        let command: AdmitActivationCommand = serde_json::from_value(serde_json::json!({
            "authority_id":"authority-a",
            "expected_scheduling_generation":1,
            "expected_dispatch_revision":0,
            "activation":{
                "id":"activation-a","agent_id":"a","state":"running",
                "cause":{"kind":"operator_input","message_id":"message-a","resume":null},
                "binding":{"kind":"work_item","work_item_id":"legacy-work"},
                "priority":"normal","preemption":"allow_operator_interjection",
                "source_revision":1,"idempotency_key":"legacy-input-a",
                "provenance":{"origin":"operator","trust":"operator_instruction",
                    "source_id":"message-a","correlation_id":null,"causation_id":null}
            }
        }))?;
        let claim: super::super::task_result_settlement::TaskResultSettlementRecord =
            serde_json::from_value(serde_json::json!({
                "result_identity":"result-a","agent_id":"a","task_id":"task-a",
                "message_id":"result-message","work_item_id":null,"rejoin_generation":1,
                "parent_turn_id":"turn-open","task_status":"completed",
                "state":"caller_admitted","activation_id":"activation-a","disposition":null,
                "created_at":now,"updated_at":now,"admitted_at":now,"settled_at":null
            }))?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO scheduler_activations(
                    agent_id,activation_id,authority_id,owner_kind,owner_id,work_item_id,
                    admitted_generation,admission_kind,lifecycle_state,idempotency_key,
                    payload_json,created_at,updated_at)
                 VALUES ('a','activation-a','authority-a','work_item','legacy-work','legacy-work',
                         1,'scheduling','running','legacy-input-a',?1,?2,?2)",
                params![serde_json::to_string(&command)?,now.to_rfc3339()],
            )?;
            tx.execute(
                "INSERT INTO task_result_settlements(
                    result_identity,agent_id,task_id,message_id,rejoin_generation,
                    parent_turn_id,state,activation_id,created_at,updated_at,admitted_at,payload_json)
                 VALUES ('result-a','a','task-a','result-message',1,'turn-open','caller_admitted',
                         'activation-a',?1,?1,?1,?2)",
                params![now.to_rfc3339(),serde_json::to_string(&claim)?],
            )?;
            Ok(())
        })?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            let commands = payloads::<AdmitActivationCommand>(tx, "scheduler_activations", "a")?;
            assert_eq!(
                commands[0].activation.state,
                ActivationLifecycleState::Cancelled
            );
            assert_eq!(commands[0].activation.cause, command.activation.cause);
            let claims = payloads::<
                super::super::task_result_settlement::TaskResultSettlementRecord,
            >(tx, "task_result_settlements", "a")?;
            assert_eq!(
                claims[0].state,
                super::super::task_result_settlement::TaskResultSettlementState::Settled
            );
            assert_eq!(
                claims[0].disposition,
                Some(TaskResultSettlementDisposition::OwnerClosed)
            );
            Ok(())
        })?;
        let before = snapshot(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        assert_eq!(snapshot(&db)?, before);
        purge_private_history(&db, "a", 1, Utc::now())
    }

    #[test]
    fn canonical_lineage_and_other_agents_history_survive_purge() -> Result<()> {
        let (_dir, db) = fixture()?;
        let lineage = crate::types::AgentLineageRecord {
            child_agent_id: "b".into(),
            parent_agent_id: "a".into(),
            creation_cause: crate::types::AgentLineageCreationCause::CreateAgent,
            revision: 1,
            created_at: Utc::now(),
        };
        db.agent_canonical_relations().upsert_lineage(&lineage)?;
        message(&db, "b", "parent-owned-history")?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_lineages WHERE child_agent_id = 'b'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(
                serde_json::from_str::<crate::types::AgentLineageRecord>(&payload)?,
                lineage
            );
            assert!(exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id = ?1)",
                "b"
            )?);
            Ok(())
        })
    }

    #[test]
    fn payload_ownership_disagreement_and_live_resources_fail_closed() -> Result<()> {
        let (_dir, db) = fixture()?;
        message(&db, "a", "message-a")?;
        fence(&db)?;
        settle_execution(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','b')
                 WHERE agent_id = 'a'",
                [],
            )?;
            Ok(())
        })?;
        assert!(purge_private_history(&db, "a", 1, Utc::now())
            .unwrap_err()
            .to_string()
            .contains("ownership index mismatch"));
        db.transaction(|tx| {
            tx.execute(
                "UPDATE messages SET payload_json = json_set(payload_json,'$.agent_id','a')
                 WHERE agent_id = 'a'",
                [],
            )?;
            Ok(())
        })?;
        let now = Utc::now();
        let task = TaskRecord {
            id: "live-task".into(),
            agent_id: "a".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        };
        assert!(db
            .tasks()
            .upsert(&task)
            .unwrap_err()
            .to_string()
            .contains("agent_cleanup_fenced"));
        // Simulate pre-existing inconsistent storage without bypassing admission in production.
        db.transaction(|tx| holon_storage::task::write_task_row_tx(tx, &task))?;
        assert!(purge_private_history(&db, "a", 1, Utc::now())
            .unwrap_err()
            .to_string()
            .contains("live resources"));
        Ok(())
    }

    #[test]
    fn purge_requires_settlement_but_does_not_audit_unrelated_search_orphans() -> Result<()> {
        let (_dir, db) = fixture()?;
        memory(&db)?;
        fence(&db)?;
        assert!(purge_private_history(&db, "a", 1, Utc::now()).is_err());
        settle_execution(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO memory_documents_fts(document_key,body) VALUES ('orphan','unknown')",
                [],
            )?;
            Ok(())
        })?;
        purge_private_history(&db, "a", 1, Utc::now())?;
        db.transaction(|tx| {
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memory_documents_fts WHERE document_key='orphan'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(
                count, 1,
                "unattributed search residue belongs to index repair"
            );
            Ok(())
        })?;
        Ok(())
    }
}
