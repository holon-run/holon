//! Single-dispatch offline settlement. None of its proof material is accepted
//! by startup recovery or by a resident command.
use super::*;
use crate::{
    ids,
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger, resident_work::WorkCaptureRequest,
    },
    runtime_db::{
        input_evidence_snapshot::maintenance::prepare_offline_input_repair_tx,
        repositories::{
            context_message_by_id_on, context_turn_by_id_on, decode_agent_identity_payload,
            decode_agent_state_payload, decode_queue_entry_payload, upsert_queue_entry_tx,
            upsert_turn_record_tx,
        },
        work_snapshot::{preflight_work_domain_snapshot_tx, WorkDomainLoadRequest},
        OfflineInputMaintenance, RuntimeDb,
    },
    types::{
        AgentStatus, QueueEntryRecord, QueueEntryStatus, TurnNoBriefReason, TurnTerminalKind,
        TurnTerminalRecord, TurnTerminalSummary,
    },
};

const OFFLINE_REPAIR_REASON: &str = "historical_terminal_settlement_reconciliation";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OfflineDispatchRepairCandidate {
    pub(crate) agent_id: String,
    pub(crate) turn_id: String,
    pub(crate) run_id: String,
    pub(crate) message_id: String,
    identity_incarnation: u64,
    turn_index: u64,
    seed_digest: String,
    fingerprint: String,
}

#[derive(Debug, thiserror::Error)]
enum OfflineRepairRefusal {
    #[error("original dispatch identity or incarnation differs")]
    OriginalIdentity,
    #[error("current execution State is still in-flight")]
    CurrentExecution,
    #[error("an execution attempt is still open")]
    OpenAttempt,
    #[error("the original dispatch has an execution attempt")]
    NonzeroAttempts,
    #[error("a task is still running or cancelling")]
    ActiveTask,
    #[error("original D1 receipt is inconsistent with the dispatch checkpoint")]
    ReceiptConflict,
}

struct HistoricalResidual {
    candidate: OfflineDispatchRepairCandidate,
    key: EpisodeMemoryKey,
    invocation: EpisodeMemoryInvocation,
    turn: TurnRecord,
    queue: QueueEntryRecord,
}

pub(crate) fn inspect_on(
    conn: &Connection,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<OfflineDispatchRepairCandidate>> {
    // Read-only audit also supports databases from before dispatch memory.
    let has_checkpoints: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                       WHERE type = 'table' AND name = 'dispatch_memory_checkpoints')",
        [],
        |row| row.get(0),
    )?;
    if !has_checkpoints {
        return Ok(None);
    }
    Ok(inspect(conn, agent_id, turn_id)?.map(|residual| residual.candidate))
}

fn inspect(conn: &Connection, agent_id: &str, turn_id: &str) -> Result<Option<HistoricalResidual>> {
    // Turn IDs are globally unique. A checkpoint under a different owner or
    // incarnation is conflicting evidence, not absence or a legacy fallback.
    let rows = conn
        .prepare(
            "SELECT agent_id, identity_incarnation, source_message_id, turn_index, state
             FROM dispatch_memory_checkpoints WHERE turn_id = ?1 LIMIT 2",
        )?
        .query_map([turn_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let [(owner, incarnation, message_id, turn_index, phase)] = rows.as_slice() else {
        ensure!(rows.is_empty(), OfflineRepairRefusal::OriginalIdentity);
        return Ok(None);
    };
    // Pending obligations belong to other recovery flows. A valid Done is
    // idempotent and needs no repair, but validate its receipt first.
    ensure!(owner == agent_id, OfflineRepairRefusal::OriginalIdentity);
    let key = EpisodeMemoryKey {
        agent_id: agent_id.into(),
        identity_incarnation: *incarnation,
        actual_dispatch_turn_id: turn_id.into(),
    };
    let invocation = EpisodeMemoryInvocation {
        message_id: message_id.to_owned(),
        turn_index: *turn_index,
    };
    let record = load_dispatch_memory_in(conn, &key, &invocation)?
        .context(DispatchMemoryError::MissingStart)?;
    let receipt = episode_memory::load_receipt(conn, &key, None, &invocation)
        .context(OfflineRepairRefusal::ReceiptConflict)?;
    if let DispatchMemoryRecord::Done { completed } = &record {
        let receipt = receipt.context(OfflineRepairRefusal::ReceiptConflict)?;
        ensure!(
            completed.receipt_digest == canonical_command_digest(&receipt)?
                && completed.committed_at == receipt.committed_at,
            OfflineRepairRefusal::ReceiptConflict
        );
        return Ok(None);
    }
    ensure!(receipt.is_none(), OfflineRepairRefusal::ReceiptConflict);
    if phase != "started" {
        return Ok(None);
    }
    let start = record.start().context(DispatchMemoryError::MissingStart)?;
    validate_dispatch_memory_members_in(conn, &record)?;

    let (registry_status, identity_json): (String, String) = conn
        .query_row(
            "SELECT status, payload_json FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .context(OfflineRepairRefusal::OriginalIdentity)?;
    let identity = decode_agent_identity_payload(&identity_json)?;
    ensure!(
        identity.agent_id == agent_id
            && identity.incarnation == *incarnation
            && identity.status == AgentRegistryStatus::Active
            && registry_status == "active",
        OfflineRepairRefusal::OriginalIdentity
    );
    let (state_status, state_json, control_revision): (String, String, u64) = conn
        .query_row(
            "SELECT status, payload_json, control_revision FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .context("original dispatch State missing")?;
    let state = decode_agent_state_payload(&state_json)?;
    ensure!(
        state.turn_index == *turn_index && state.working_memory == start.baseline,
        DispatchMemoryError::BaselineAdvanced
    );
    let turn = context_turn_by_id_on(conn, Some(agent_id), turn_id)?
        .context("original dispatch Turn missing")?;
    let run_id = turn
        .run_id
        .as_ref()
        .filter(|id| !id.trim().is_empty())
        .context("original dispatch Turn has no run")?;
    let (turn_index_sql, run_sql, terminal_sql): (u64, Option<String>, Option<String>) = conn.query_row(
        "SELECT turn_index, run_id, terminal_kind FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    ensure!(
        turn.agent_id == agent_id
            && turn.turn_id == turn_id
            && turn.turn_index == *turn_index
            && turn_index_sql == *turn_index
            && run_sql.as_ref() == Some(run_id)
            && (turn.input_message_ids.contains(message_id)
                || turn
                    .trigger
                    .as_ref()
                    .and_then(|value| value.message_id.as_ref())
                    == Some(message_id)),
        "original dispatch Turn/source differs"
    );
    ensure!(
        !turn.external_side_effect_possible,
        "original dispatch has an unresolved external side-effect fence"
    );
    ensure!(
        match (terminal_sql.as_deref(), turn.terminal.as_ref()) {
            (None, None) => true,
            (Some("interrupted"), Some(terminal)) =>
                terminal.kind == TurnTerminalKind::Interrupted
                    && terminal.reason.as_deref() != Some("agent_stopped"),
            _ => false,
        },
        "original Turn has a different terminal disposition"
    );
    let assignment: Option<(String, String)> = conn
        .query_row(
            "SELECT agent_id, turn_id FROM conversation_input_assignments WHERE message_id = ?1",
            [message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    ensure!(
        assignment
            .as_ref()
            .is_none_or(|(owner, assigned)| owner == agent_id && assigned == turn_id),
        "original dispatch source is assigned to another Turn"
    );
    let source = context_message_by_id_on(conn, Some(agent_id), message_id)?
        .context("original dispatch source missing")?;
    ensure!(
        source.id == *message_id
            && source.agent_id == agent_id
            && source.message_seq == Some(start.source_sequence)
            && source.kind == start.source_kind,
        "original dispatch source differs"
    );
    let (queue_owner, status, payload): (String, String, String) = conn
        .query_row(
            "SELECT agent_id, status, payload_json FROM queue_entries WHERE message_id = ?1",
            [message_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .context("original dispatch Queue entry missing")?;
    let queue = decode_queue_entry_payload(&payload)?;
    ensure!(
        queue_owner == agent_id
            && queue.agent_id == agent_id
            && queue.message_id == *message_id
            && matches!(
                (status.as_str(), &queue.status),
                ("dequeued", QueueEntryStatus::Dequeued)
                    | ("interrupted", QueueEntryStatus::Interrupted)
            ),
        "original dispatch Queue entry differs"
    );
    let (open, original_attempt): (bool, bool) = conn.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1 AND lifecycle_state = 'open'),
            EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1 AND (
                json_extract(payload_json, '$.turn_id') = ?2
                OR json_extract(payload_json, '$.run_id') = ?3
                OR json_extract(payload_json, '$.source_message_id') = ?4
                OR json_extract(source_identity_json, '$.message_id') = ?4))",
        params![agent_id, turn_id, run_id, message_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    ensure!(!open, OfflineRepairRefusal::OpenAttempt);
    ensure!(!original_attempt, OfflineRepairRefusal::NonzeroAttempts);
    // Normal terminal settlement, idle projection, and failure cleanup retain
    // the historical turn and execution binding while clearing only the run
    // pointer. Accept exactly that residue as evidence the run ended; any
    // other live ownership still refuses the repair.
    ensure!(
        state.id == agent_id
            && state.status != AgentStatus::AwakeRunning
            && state_status != "awake_running"
            && state.current_run_id.is_none()
            && state
                .current_turn_id
                .as_deref()
                .is_none_or(|current_turn_id| current_turn_id == turn_id)
            && state
                .current_execution_binding
                .as_ref()
                .is_none_or(|binding| {
                    binding.turn_id == turn_id && binding.source_message_id == *message_id
                }),
        OfflineRepairRefusal::CurrentExecution
    );
    let active_task: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE status IN ('running','cancelling') AND
         (owner_agent_id = ?1 OR parent_agent_id = ?1 OR child_agent_id = ?1 OR last_turn_id = ?2))",
        params![agent_id, turn_id],
        |row| row.get(0),
    )?;
    ensure!(!active_task, OfflineRepairRefusal::ActiveTask);
    let fingerprint = canonical_command_digest(&(
        &identity,
        &state,
        control_revision,
        &turn,
        assignment,
        &source,
        &queue,
        &record,
    ))?;
    let candidate = OfflineDispatchRepairCandidate {
        agent_id: agent_id.into(),
        turn_id: turn_id.into(),
        run_id: run_id.clone(),
        message_id: message_id.clone(),
        identity_incarnation: *incarnation,
        turn_index: *turn_index,
        seed_digest: record.seed_digest().to_owned(),
        fingerprint,
    };
    Ok(Some(HistoricalResidual {
        candidate,
        key,
        invocation,
        turn,
        queue,
    }))
}

pub(crate) fn apply_tx(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    maintenance: &OfflineInputMaintenance<'_>,
    expected: &OfflineDispatchRepairCandidate,
) -> Result<bool> {
    maintenance.validate_database(db)?;
    let Some(residual) = inspect(tx, &expected.agent_id, &expected.turn_id)? else {
        let key = EpisodeMemoryKey {
            agent_id: expected.agent_id.clone(),
            identity_incarnation: expected.identity_incarnation,
            actual_dispatch_turn_id: expected.turn_id.clone(),
        };
        let invocation = EpisodeMemoryInvocation {
            message_id: expected.message_id.clone(),
            turn_index: expected.turn_index,
        };
        // inspect already checked the Done checkpoint against its D1 receipt.
        // Accept replay only for that same immutable input seed and address.
        if load_dispatch_memory_tx(tx, &key, &invocation)?.is_some_and(|record| {
            matches!(record, DispatchMemoryRecord::Done { .. })
                && record.seed_digest() == expected.seed_digest
        }) {
            return Ok(false);
        }
        anyhow::bail!("offline zero-attempt repair candidate no longer exists");
    };
    ensure!(
        &residual.candidate == expected,
        "offline zero-attempt repair evidence changed"
    );
    repair_residual_tx(tx, db, maintenance, residual, Utc::now())?;
    Ok(true)
}

fn repair_residual_tx(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    maintenance: &OfflineInputMaintenance<'_>,
    residual: HistoricalResidual,
    now: DateTime<Utc>,
) -> Result<()> {
    let HistoricalResidual {
        candidate,
        key,
        invocation,
        mut turn,
        mut queue,
    } = residual;
    let scope = scope(&key);
    let binding = load_dispatch_memory_binding_by_turn_tx(tx, &scope, &candidate.turn_id)?
        .context(DispatchMemoryError::MissingStart)?;
    ensure!(
        binding.invocation() == &invocation,
        "offline dispatch binding differs"
    );
    let frozen = FrozenEpisodeMemoryValues {
        timestamp: now,
        initial_builder_id: ids::episode_id(),
        fallback_builder_id: ids::episode_id(),
        next_builder_id: ids::episode_id(),
        audit_event_id: ids::audit_event_id(),
    };
    let finish = prepare_dispatch_memory_finish_tx(tx, &binding, &frozen)?;
    let memory = DispatchMemoryIntent::Finish { binding, frozen };
    let mut capture = WorkCaptureRequest::current();
    capture.required_turn_ids.insert(candidate.turn_id);
    capture
        .required_trigger_message_ids
        .insert(invocation.message_id);
    let ledger = InputEvidenceBudgetLedger::default();
    let limits = ledger.limits();
    let request = WorkDomainLoadRequest {
        capture,
        record_limit: usize::try_from(limits.record_limit)?,
        byte_limit: usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .context("offline memory acquisition limit overflow")?,
        )?,
    };
    let mut budget = DispatchMemoryTransactionBudget::prepare_tx(tx, &memory, &request, &ledger)?;
    let roots = memory.input_roots().into_iter().collect::<Vec<_>>();
    let input =
        prepare_offline_input_repair_tx(tx, db, &scope.agent_id, &roots, &[], Some(maintenance))?;

    if turn.terminal.is_none() {
        let terminal = TurnTerminalRecord {
            turn_id: turn.turn_id.clone(),
            turn_index: turn.turn_index,
            kind: TurnTerminalKind::Interrupted,
            reason: Some(OFFLINE_REPAIR_REASON.into()),
            last_assistant_message: None,
            no_brief_reason: turn
                .produced_brief_ids
                .is_empty()
                .then_some(TurnNoBriefReason::Interrupted),
            checkpoint: None,
            completed_at: now.max(turn.created_at),
            duration_ms: 0,
        };
        turn.terminal = Some(TurnTerminalSummary::from_terminal(&terminal));
        upsert_turn_record_tx(tx, &turn)?;
    }
    if queue.status == QueueEntryStatus::Dequeued {
        queue.status = QueueEntryStatus::Interrupted;
        queue.updated_at = now.max(queue.updated_at);
        ensure!(
            upsert_queue_entry_tx(tx, &queue)?,
            "original Queue interruption did not persist"
        );
    }
    input.finish_tx(tx)?;
    budget.before_finalizer_tx(tx)?;
    // This finite selection belongs to the original dispatch, not the
    // resident Work window. Qualify it without publishing a new Work view.
    let final_snapshot = preflight_work_domain_snapshot_tx(tx, &scope, &request)?
        .require_current()
        .context("qualify final Work for offline dispatch settlement")?;
    let state = final_snapshot
        .facts
        .into_owned_state()?
        .context("offline memory final State missing")?;
    let work = final_snapshot.resident.capture(&request.capture)?;
    let admitted = budget.capture_final_work(tx, &work, &state)?;
    // The shared finalizer computes the episode plan from final durable
    // Work and issues the real D1 receipt before changing Start to Done.
    finish_dispatch_memory_tx(finish, &state, admitted, &request, None)?;
    Ok(())
}
