//! Scoped canonical writer acknowledgements. Every helper borrows the original
//! transaction; callers supply their already-reserved identity namespace.

use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::{
    runtime::resident_input_evidence::{
        CommittedInputEvidenceDelta, InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope,
    },
    runtime_db::input_evidence_snapshot::{
        register_committed_input_evidence_tx, register_committed_input_evidence_with_mint_tx,
        replay_committed_input_append_tx, CanonicalInputEvidence,
    },
    types::{AgentIdentityRecord, AgentRegistryStatus},
};

#[derive(Debug, Clone)]
pub(crate) struct InputEvidenceCommit<T> {
    pub current_read_writes: Option<super::current_read_writes::CommittedCurrentWrites>,
    pub record: T,
    pub input_delta: CommittedInputEvidenceDelta,
    pub agent_state: Option<super::transitions::AgentStateMutation>,
    pub work_delta: Option<crate::runtime::resident_work::CommittedWorkDelta>,
    pub task_delta: Option<crate::runtime::resident_task::CommittedTaskDelta>,
}

pub(crate) fn validate_input_evidence_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    agent_id: &str,
) -> Result<()> {
    ensure!(
        scope.agent_id == agent_id && scope.identity_incarnation > 0,
        "input evidence writer scope differs from the reserved namespace"
    );
    let check: Option<(bool, bool)> = tx
        .query_row(
            "SELECT
                json_type(payload_json) = 'object',
                status = 'active'
                  AND json_extract(payload_json, '$.agent_id') = ?1
                  AND json_extract(payload_json, '$.status') = 'active'
                  AND (CASE
                         WHEN json_type(payload_json, '$.incarnation') IS NULL THEN 1
                         WHEN json_type(payload_json, '$.incarnation') = 'integer'
                           AND json_extract(payload_json, '$.incarnation') > 0
                         THEN json_extract(payload_json, '$.incarnation')
                       END) = ?2
             FROM agent_identities
             WHERE agent_id = ?1",
            params![agent_id, i64::try_from(scope.identity_incarnation)?],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((is_object, scope_current)) = check else {
        bail!("input evidence writer requires its durable identity");
    };
    ensure!(is_object, "invalid agent identity payload");
    ensure!(
        scope_current,
        "input evidence writer identity incarnation is no longer current"
    );
    Ok(())
}

/// A conservative owner group may include an uncreated identity. This member
/// has no business writes or evidence delta; only its original gate is shared.
pub(crate) fn validate_readonly_input_reservation_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<()> {
    let facts =
        super::context_inputs::ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
    if facts.identity.is_some() {
        super::input_evidence_snapshot::require_original_input_recovery_scope(tx, scope)?;
    } else {
        ensure!(
            facts.state.is_none(),
            "read-only input reservation has State without a durable identity"
        );
    }
    Ok(())
}

pub(crate) fn acknowledge_input_evidence_tx<T>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: T,
    facts: &[CanonicalInputEvidence],
) -> Result<InputEvidenceCommit<T>> {
    Ok(input_evidence_commit(
        record,
        register_committed_input_evidence_tx(tx, scope, facts)?,
    ))
}

pub(crate) fn acknowledge_input_evidence_with_mint_tx<T>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: T,
    facts: &[CanonicalInputEvidence],
    mint: Option<&mut super::scoped_input_writes::ScopedInputWriteMint<'_, '_>>,
) -> Result<InputEvidenceCommit<T>> {
    Ok(input_evidence_commit(
        record,
        register_committed_input_evidence_with_mint_tx(tx, scope, facts, mint)?,
    ))
}

pub(super) fn acknowledge_input_append_with_mint_tx<T>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: T,
    fact: CanonicalInputEvidence,
    inserted: bool,
    mint: Option<&mut super::scoped_input_writes::ScopedInputWriteMint<'_, '_>>,
) -> Result<InputEvidenceCommit<T>> {
    let delta = if inserted {
        register_committed_input_evidence_with_mint_tx(
            tx,
            scope,
            std::slice::from_ref(&fact),
            mint,
        )?
    } else {
        replay_committed_input_append_tx(tx, scope, &fact)?
    };
    Ok(input_evidence_commit(record, delta))
}

fn input_evidence_commit<T>(
    record: T,
    input_delta: CommittedInputEvidenceDelta,
) -> InputEvidenceCommit<T> {
    InputEvidenceCommit {
        current_read_writes: None,
        work_delta: None,
        task_delta: None,
        record,
        input_delta,
        agent_state: None,
    }
}

/// Multiple pieces of one transaction may refresh the same related alias.
/// The later exact readback wins by monotonic revision; an equal revision may
/// never claim different bytes. This does not combine different transactions.
pub(crate) fn merge_input_evidence_delta(
    into: &mut CommittedInputEvidenceDelta,
    delta: CommittedInputEvidenceDelta,
) -> Result<()> {
    ensure!(
        into.query_advance.is_none() && delta.query_advance.is_none(),
        "Input birth publication must follow all original D3 delta merges"
    );
    into.replay_source_absences.retain(|_, proof| {
        !delta
            .records
            .iter()
            .map(|record| &record.locator.key)
            .chain(delta.removals.iter().map(|removal| &removal.key))
            .any(|key| proof.observes_key(key))
    });
    if let Some(invalidation) = delta.output_recall_invalidation {
        if let Some(existing) = &into.output_recall_invalidation {
            existing.merge(&invalidation)?;
        } else {
            into.output_recall_invalidation = Some(invalidation);
        }
    }
    for record in delta.records {
        ensure!(
            !into
                .removals
                .iter()
                .any(|removed| removed.key == record.locator.key),
            "one evidence transaction both prunes and publishes the same record"
        );
        if let Some(index) = into
            .records
            .iter()
            .position(|old| old.locator.key == record.locator.key)
        {
            let old = &into.records[index];
            ensure!(
                old.locator.scope == record.locator.scope,
                "mixed evidence scopes"
            );
            ensure!(
                old.locator.revision <= record.locator.revision,
                "evidence transaction delta moved backwards"
            );
            if old.locator.revision == record.locator.revision {
                ensure!(old == &record, "same evidence revision has different facts");
            }
            into.records[index] = record;
        } else {
            into.records.push(record);
        }
    }
    for removal in delta.removals {
        ensure!(
            !into
                .records
                .iter()
                .any(|record| record.locator.key == removal.key),
            "one evidence transaction both publishes and prunes the same record"
        );
        into.removals.push(removal);
    }
    into.execution.merge(delta.execution)?;
    into.turn_transcript_keys.extend(delta.turn_transcript_keys);
    into.message_turn_keys.extend(delta.message_turn_keys);
    for (id, proof) in delta.replay_source_absences {
        let source = InputEvidenceKey::new(InputEvidenceFamily::Turn, &proof.source_turn_id);
        ensure!(
            into.records
                .iter()
                .any(|record| { record.locator.key.id == id && proof.matches(record) })
                && !into
                    .records
                    .iter()
                    .any(|record| record.locator.key == source)
                && !into.removals.iter().any(|removal| removal.key == source),
            "merged replay absence differs from final evidence"
        );
        into.replay_source_absences.insert(id, proof);
    }
    Ok(())
}

/// Used only by the retention coordinator to plan reservations. The SQL
/// transaction revalidates the exact supplied scope before deleting any rows.
pub(crate) fn current_input_evidence_scopes_tx(
    tx: &Transaction<'_>,
    agents: &std::collections::BTreeSet<String>,
) -> Result<Vec<InputEvidenceScope>> {
    let mut scopes = Vec::new();
    for agent in agents {
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                [agent],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else { continue };
        let identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
        ensure!(
            identity.agent_id == *agent && identity.incarnation > 0,
            "retention identity projection mismatch"
        );
        if identity.status == AgentRegistryStatus::Active {
            scopes.push(InputEvidenceScope {
                agent_id: agent.clone(),
                identity_incarnation: identity.incarnation,
            });
        }
    }
    Ok(scopes)
}

#[cfg(test)]
#[path = "input_evidence_writes_tests.rs"]
mod tests;
