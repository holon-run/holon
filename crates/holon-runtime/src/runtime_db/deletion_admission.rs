//! Shared, transactional deletion evidence. Preview never repairs a projection.
use super::evidence::{append_audit_event_tx, upsert_agent_state_tx};
use crate::types::{
    AgentIdentityRecord, AgentState, AgentStatus, AuditEvent, TurnRecord, TurnTerminalSummary,
};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction};

#[derive(Debug, Clone)]
pub(crate) struct DeletionAdmissionExecutionUnsettled {
    reason: &'static str,
    message: String,
}

impl DeletionAdmissionExecutionUnsettled {
    pub(crate) fn new(reason: &'static str, message: String) -> Self {
        Self { reason, message }
    }

    pub(crate) const fn reason(&self) -> &'static str {
        self.reason
    }
}

impl std::fmt::Display for DeletionAdmissionExecutionUnsettled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DeletionAdmissionExecutionUnsettled {}

pub(crate) fn terminal_candidate(state: &AgentState) -> Option<&str> {
    let terminal = state.last_turn_terminal.as_ref()?;
    let turn = state.current_turn_id.as_deref().or_else(|| {
        state
            .current_execution_binding
            .as_ref()
            .map(|b| b.turn_id.as_str())
    })?;
    if turn.is_empty()
        || terminal.turn_id != turn
        || terminal.turn_index != state.turn_index
        || state.current_run_id.is_some()
        || state.status == AgentStatus::AwakeRunning
        || state
            .current_execution_binding
            .as_ref()
            .is_some_and(|b| b.turn_id != turn)
    {
        return None;
    }
    Some(turn)
}

pub(super) fn stale_projection_tx(tx: &Transaction<'_>, state: &AgentState) -> Result<bool> {
    let Some(turn_id) = terminal_candidate(state) else {
        return Ok(false);
    };
    let Some(raw) = tx.query_row(
        "SELECT payload_json FROM turn_records WHERE agent_id=?1 AND turn_id=?2
         AND terminal_kind IS NOT NULL
         AND NOT EXISTS (SELECT 1 FROM turn_records WHERE agent_id=?1 AND terminal_kind IS NULL)
         AND NOT EXISTS (SELECT 1 FROM execution_protocol_attempts WHERE agent_id=?1 AND lifecycle_state='open')",
        [&state.id, turn_id], |r| r.get::<_, String>(0)
    ).optional()? else {return Ok(false);};
    let turn: TurnRecord = serde_json::from_str(&raw)?;
    Ok(turn.agent_id == state.id
        && turn.turn_id == turn_id
        && turn.turn_index == state.turn_index
        && turn.terminal
            == state
                .last_turn_terminal
                .as_ref()
                .map(TurnTerminalSummary::from_terminal)
        && state
            .current_turn_work_item_id
            .as_ref()
            .is_none_or(|id| Some(id) == turn.current_work_item_id.as_ref())
        && state.current_execution_binding.as_ref().is_none_or(|b| {
            b.work_item_id == turn.current_work_item_id
                && b.owner == turn.owner
                && turn.input_message_ids.contains(&b.source_message_id)
        }))
}

/// Called after authorization/CAS, in the same transaction as the fence.
pub(super) fn reconcile_tx(tx: &Transaction<'_>, identity: &AgentIdentityRecord) -> Result<()> {
    let Some(raw) = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id=?1",
            [&identity.agent_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let mut state: AgentState = serde_json::from_str(&raw)?;
    if state.id != identity.agent_id {
        return Err(anyhow::Error::new(
            DeletionAdmissionExecutionUnsettled::new(
                "state_owner_mismatch",
                "unknown_execution: state owner mismatch".to_owned(),
            ),
        ));
    }
    if state.current_turn_id.is_none()
        && state.current_execution_binding.is_none()
        && state.current_turn_work_item_id.is_none()
    {
        return Ok(());
    }
    if !stale_projection_tx(tx, &state)? {
        return Err(anyhow::Error::new(
            DeletionAdmissionExecutionUnsettled::new(
                "no_matching_terminal_evidence",
                format!(
                    "unknown_execution: no matching terminal evidence for {}",
                    identity.agent_id
                ),
            ),
        ));
    }
    append_audit_event_tx(
        tx,
        None,
        &AuditEvent::legacy(
            "agent_deletion_projection_reconciled",
            serde_json::json!({"agent_id": identity.agent_id, "incarnation": identity.incarnation,
            "revision":identity.revision,"kind":"stale_projection","turn_id": terminal_candidate(&state)}),
        ),
    )?;
    crate::runtime::scheduler::clear_active_execution_projection(&mut state);
    upsert_agent_state_tx(tx, &state)
}
