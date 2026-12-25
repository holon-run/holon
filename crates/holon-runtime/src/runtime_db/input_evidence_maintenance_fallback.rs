//! The retired scheduler fallback has its own terminal semantics. Its bounded
//! provenance is tied to this original transaction, not an Interrupt receipt.
use super::*;
use crate::domain::execution_protocol::{
    ExecutionAttempt, ExecutionAttemptState, ExecutionProtocolState,
};
use crate::runtime_db::retired_scheduler_cleanup::{
    RetiredSchedulerCleanupBlocker, RetiredSchedulerCleanupBlockerKind,
};

pub(crate) struct PreparedFallbackInputs {
    original: PreparedOfflineInputRepair,
    active: Option<InputEvidenceScope>,
    recovery_message: Key,
    outcomes: BTreeMap<Key, ExecutionAttempt>,
    changed: BTreeSet<Key>,
}

pub(crate) fn prepare_tx(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    agent: &str,
    state: &ExecutionProtocolState,
    blockers: &[RetiredSchedulerCleanupBlocker],
    recovery_message_id: &str,
    authority: Option<&OfflineInputMaintenance<'_>>,
) -> Result<PreparedFallbackInputs> {
    let mut keys = BTreeSet::new();
    let mut outcomes = BTreeMap::new();
    for attempt in state
        .attempts
        .values()
        .filter(|a| a.state == ExecutionAttemptState::Open)
    {
        keys.insert(Key::new(Family::Attempt, &attempt.attempt_id));
        if let Some(source) = &attempt.source_message_id {
            keys.insert(Key::new(Family::Message, source));
        }
        outcomes.insert(
            Key::new(
                Family::Outcome,
                format!("retired-scheduler-cleanup:{}", attempt.attempt_id),
            ),
            attempt.clone(),
        );
    }
    for blocker in blockers {
        match blocker.kind {
            RetiredSchedulerCleanupBlockerKind::InFlightExecutionWorkItem => {
                keys.insert(Key::new(Family::WorkExecution, &blocker.record_id));
            }
            RetiredSchedulerCleanupBlockerKind::DequeuedQueueEntry => {
                keys.insert(Key::new(Family::Message, &blocker.record_id));
            }
            _ => {}
        }
    }
    let mut original = prepare_offline_input_repair_with_retired_work_tx(
        tx,
        db,
        agent,
        &keys.into_iter().collect::<Vec<_>>(),
        &[],
        authority,
        Some(&state.work_items),
    )?;
    // The fallback updates only blocked Work rows and open Attempts.
    // Protected Message bodies and settled sibling Attempts were inspected
    // to prove authority, but are not part of this writer's ACK.
    let mut changed = original
        .allowed
        .iter()
        .filter(|key| match key.family {
            Family::Attempt => state
                .attempts
                .get(&key.id)
                .is_some_and(|attempt| attempt.state == ExecutionAttemptState::Open),
            Family::WorkExecution => blockers.iter().any(|blocker| {
                blocker.kind == RetiredSchedulerCleanupBlockerKind::InFlightExecutionWorkItem
                    && blocker.record_id == key.id
            }),
            _ => false,
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    outcomes.retain(|_, attempt| {
        original
            .allowed
            .contains(&Key::new(Family::Attempt, &attempt.attempt_id))
            && attempt
                .source_message_id
                .as_ref()
                .is_some_and(|id| original.allowed.contains(&Key::new(Family::Message, id)))
    });
    let recovery_message = Key::new(Family::Message, recovery_message_id);
    let active = if authority.is_some() {
        bound_repair_identity_tx(tx, agent)?
            .filter(|i| i.status == AgentRegistryStatus::Active)
            .map(|i| InputEvidenceScope {
                agent_id: agent.into(),
                identity_incarnation: i.incarnation,
            })
    } else {
        None
    };
    match &mut original.role {
        RepairRole::Current(scope, proof) => {
            let mut derived = outcomes.keys().cloned().collect::<BTreeSet<_>>();
            // Deleting may only derive a recovery event from its original roots.
            if active.is_none() && !original.allowed.is_empty() {
                derived.insert(recovery_message.clone());
            }
            *proof = ExistingAdmissionInputProof::prepare_tx(
                tx,
                scope,
                original.allowed.clone(),
                derived.clone(),
            )?;
            changed.extend(derived.iter().cloned());
            original.allowed.extend(derived);
        }
        RepairRole::Unqualified => {
            outcomes.clear();
        }
    }
    Ok(PreparedFallbackInputs {
        original,
        active,
        recovery_message,
        outcomes,
        changed,
    })
}

impl PreparedFallbackInputs {
    /// `inserted` is the actual append result from this original transaction.
    pub(crate) fn finish_tx(
        self,
        tx: &Transaction<'_>,
        message: &MessageEnvelope,
        inserted: bool,
    ) -> Result<()> {
        ensure!(
            inserted
                && message.id == self.recovery_message.id
                && message.agent_id == self.original.agent,
            "fallback recovery message was not newly inserted in its original transaction"
        );
        for (key, before) in &self.outcomes {
            validate_terminal_tx(tx, &self.original.agent, key, before)?;
        }
        match self.original.role {
            RepairRole::Current(scope, proof) => {
                let records = exact_records_tx(tx, &self.original.agent, &self.changed)?;
                register_committed_input_evidence_inner_tx(
                    tx,
                    &scope,
                    &records,
                    Some(&proof),
                    None,
                    InputWrite::Exact,
                )?;
            }
            RepairRole::Unqualified => {}
        }
        if let Some(scope) = self.active {
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Message(message.clone())],
            )?;
        }
        Ok(())
    }
}
fn exact_records_tx(
    tx: &Transaction<'_>,
    agent: &str,
    keys: &BTreeSet<Key>,
) -> Result<Vec<CanonicalInputEvidence>> {
    keys.iter()
        .map(|key| {
            decode_canonical_on(
                tx,
                agent,
                key,
                &payload_on(tx, agent, key)?.context("fallback actual row missing")?,
            )
        })
        .collect()
}
fn validate_terminal_tx(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    before: &ExecutionAttempt,
) -> Result<()> {
    let payload = payload_on(tx, agent, &Key::new(Family::Attempt, &before.attempt_id))?
        .context("fallback predecessor missing")?;
    let mut expected = before.clone();
    let actual: ExecutionAttempt = serde_json::from_str(&payload)?;
    ensure!(
        before.state == ExecutionAttemptState::Open
            && actual.state == ExecutionAttemptState::Interrupted
            && actual.terminal_outcome_id.as_deref() == Some(key.id.as_str())
            && actual.terminal_at.is_some(),
        "fallback predecessor did not make its exact terminal transition"
    );
    expected.state = actual.state.clone();
    expected.terminal_outcome_id = actual.terminal_outcome_id.clone();
    expected.terminal_at = actual.terminal_at.clone();
    ensure!(
        expected == actual,
        "fallback changed predecessor identity/source/fences"
    );
    validate_created_outcome_tx(tx, agent, key, before)
}
pub(in crate::runtime_db::input_evidence_snapshot) fn validate_created_outcome_tx(
    tx: &Transaction<'_>,
    agent: &str,
    key: &Key,
    before: &ExecutionAttempt,
) -> Result<()> {
    let payload = payload_on(tx, agent, key)?.context("fallback Outcome missing")?;
    let record = decode_canonical_on(tx, agent, key, &payload)?;
    let CanonicalInputEvidence::Outcome(outcome) = record else {
        unreachable!()
    };
    let expected =
        crate::runtime_db::retired_scheduler_cleanup::fallback_outcome(before, &outcome.created_at);
    ensure!(
        outcome == expected,
        "fallback Outcome differs from original terminal semantics"
    );
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_maintenance_fallback_tests.rs"]
mod tests;
