//! Canonical turn allocation and its state/input projection commit.

use anyhow::{anyhow, ensure, Result};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::domain::execution_protocol::{ExecutionAttempt, ExecutionAttemptState};
use crate::runtime::resident_input_evidence::InputEvidenceScope;
use crate::types::{
    AgentIdentityRecord, AgentRegistryStatus, AgentState, ExecutionAdmissionProvenance, TurnRecord,
};

#[cfg(test)]
use super::evidence::upsert_agent_state_tx;
#[cfg(test)]
use super::repositories::{upsert_turn_record_tx, validate_turn_record_identity};
use super::{RuntimeStateTransitionConflict, TurnRecordRepository};

impl TurnRecordRepository<'_> {
    /// Only the allocation scalar is read; retained Turn bodies are not inputs.
    pub(crate) fn prepare_next_index(
        &self,
        scope: &InputEvidenceScope,
        current_index: u64,
    ) -> Result<u64> {
        self.db.read_for_preparation(|tx| {
            super::input_evidence_writes::validate_input_evidence_scope_tx(
                tx,
                scope,
                &scope.agent_id,
            )?;
            next_turn_index_tx(tx, &scope.agent_id, current_index)
        })
    }

    #[cfg(test)]
    pub(crate) fn start(
        &self,
        expected: Option<&AgentState>,
        state: &AgentState,
        record: &TurnRecord,
        incarnation: u64,
    ) -> Result<AgentState> {
        ensure!(
            state.id == record.agent_id
                && expected.is_none_or(|expected| expected.id == state.id)
                && state.current_turn_id.as_deref() == Some(record.turn_id.as_str())
                && state.current_run_id == record.run_id
                && record.terminal.is_none(),
            "turn start requires matching state and nonterminal turn identity"
        );
        self.db.transaction(|tx| {
            validate_start_admission_tx(tx, state, record, incarnation)?;
            let actual = super::repositories::projected_agent_state_on(tx, &state.id)?;
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM turn_records WHERE turn_id = ?1",
                    [&record.turn_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
                .transpose()?;
            let mut state = state.clone();
            let mut record = record.clone();
            if let Some(existing) = existing {
                record.turn_index = existing.turn_index;
                record.created_at = existing.created_at;
                validate_turn_record_identity(&existing, &record)?;
                state.turn_index = existing.turn_index;
                ensure!(
                    existing.terminal.is_none(),
                    "cannot restart a terminal turn"
                );
                if actual.as_ref() != Some(&state) {
                    return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                        "turn start",
                        &record.turn_id,
                    )
                    .into());
                }
                // Do not replace evidence accumulated since the original start.
                return Ok(state);
            }
            if actual.as_ref() != expected {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "agent_state",
                    &state.id,
                )
                .into());
            }
            let next = next_turn_index_tx(tx, &state.id, 0)?;
            ensure!(
                actual.as_ref().is_none_or(|state| state.turn_index < next),
                "persisted turn counter is outside its canonical integer range"
            );
            state.turn_index = next;
            record.turn_index = state.turn_index;
            upsert_agent_state_tx(tx, &state)?;
            // Includes input assignment and conversation revisions in this transaction.
            upsert_turn_record_tx(tx, &record)?;
            Ok(state)
        })
    }
}

fn next_turn_index_tx(tx: &Transaction<'_>, agent_id: &str, current_index: u64) -> Result<u64> {
    let current = i64::try_from(current_index)
        .map_err(|_| anyhow!("turn index exceeds SQLite integer range"))?;
    let retained: Option<i64> = tx.query_row(
        "SELECT MAX(turn_index) FROM turn_records WHERE agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )?;
    let persisted: Option<i64> = tx
        .query_row(
            "SELECT turn_index FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    retained
        .unwrap_or(0)
        .max(persisted.unwrap_or(0))
        .max(current)
        .checked_add(1)
        .filter(|next| *next > 0)
        .map(|next| next as u64)
        .ok_or_else(|| anyhow!("turn index exceeds SQLite integer range"))
}

/// The prepared State, Turn and dispatch memory share an index before commit.
/// A concurrent history advance must reject that command, never renumber it.
pub(super) fn validate_prepared_turn_index_tx(
    tx: &Transaction<'_>,
    record: &TurnRecord,
) -> Result<()> {
    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT agent_id, turn_index FROM turn_records WHERE turn_id = ?1",
            [&record.turn_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let matches = match existing {
        Some((agent_id, index)) => {
            agent_id == record.agent_id && u64::try_from(index) == Ok(record.turn_index)
        }
        None => record.turn_index == next_turn_index_tx(tx, &record.agent_id, 0)?,
    };
    ensure!(
        matches,
        RuntimeStateTransitionConflict::concurrent_mutation("turn index", &record.turn_id)
    );
    Ok(())
}

pub(super) fn validate_start_admission_tx(
    tx: &Transaction<'_>,
    state: &AgentState,
    record: &TurnRecord,
    incarnation: u64,
) -> Result<()> {
    let identity = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&state.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<AgentIdentityRecord>(&payload))
        .transpose()?;
    ensure!(
        identity.as_ref().map_or(incarnation == 1, |identity| {
            identity.incarnation == incarnation && identity.status == AgentRegistryStatus::Active
        }),
        "turn start agent incarnation is no longer active"
    );
    let Some(binding) = state.current_execution_binding.as_ref() else {
        return Ok(());
    };
    ensure!(
        binding.turn_id == record.turn_id
            && binding.work_item_id == record.current_work_item_id
            && record
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(binding.source_message_id.as_str()),
        "turn start execution binding does not match its input"
    );
    let Some(provenance) = binding.admission_provenance.as_ref() else {
        return Ok(());
    };
    let ExecutionAdmissionProvenance::Canonical { activation_id, .. } = provenance else {
        return Err(anyhow!("turn start requires canonical execution admission"));
    };
    ensure!(
        binding.activation_id.as_ref() == Some(activation_id),
        "turn start activation mismatch"
    );
    let payload: String = tx.query_row(
        "SELECT payload_json FROM execution_protocol_attempts
         WHERE agent_id = ?1 AND attempt_id = ?2",
        params![state.id, activation_id],
        |row| row.get(0),
    )?;
    let attempt: ExecutionAttempt = serde_json::from_str(&payload)?;
    let owner = attempt.turn_owner();
    // An attempt retains its ingress turn across recovery; the replay execution
    // gets a new turn identity, so those two turn ids must not be equated here.
    ensure!(
        attempt.agent_id == state.id
            && attempt.binding.matches_agent_partition(&state.id)
            && attempt.attempt_id == *activation_id
            && attempt.state == ExecutionAttemptState::Open
            && attempt.source_message_id.as_ref() == Some(&binding.source_message_id)
            && attempt
                .run_id
                .as_ref()
                .is_none_or(|id| Some(id) == state.current_run_id.as_ref())
            && record.owner.as_ref() == Some(&owner)
            && record.attribution == attempt.binding.turn_attribution()
            && binding.claimed_work_revision == attempt.admitted_fences.work_item_source_revision,
        "turn start canonical execution admission is stale or conflicting"
    );
    Ok(())
}

#[cfg(any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b"))]
#[cfg(test)]
mod tests;
