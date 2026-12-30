//! Scoped canonical writer acknowledgements. Every helper borrows the original
//! transaction; callers supply their already-reserved identity namespace.

use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::{
    runtime::resident_input_evidence::CommittedInputRegistration,
    runtime_db::input_evidence_snapshot::{
        register_committed_input_evidence_tx, replay_committed_input_append_tx,
        CanonicalInputEvidence,
    },
    types::{AgentIdentityRecord, AgentRegistryStatus},
};
pub use holon_domain::InputEvidenceScope;

#[derive(Debug, Clone)]
pub(crate) struct InputEvidenceCommit<T> {
    pub current_read_writes: Option<super::current_read_writes::CommittedCurrentWrites>,
    pub record: T,
    pub input_delta: CommittedInputRegistration,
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

pub(super) fn acknowledge_input_append_tx<T>(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    record: T,
    fact: CanonicalInputEvidence,
    inserted: bool,
) -> Result<InputEvidenceCommit<T>> {
    let delta = if inserted {
        register_committed_input_evidence_tx(tx, scope, std::slice::from_ref(&fact))?
    } else {
        replay_committed_input_append_tx(tx, scope, &fact)?
    };
    Ok(input_evidence_commit(record, delta))
}

fn input_evidence_commit<T>(
    record: T,
    input_delta: CommittedInputRegistration,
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
/// The later exact readback wins by monotonic revision; a single transaction
/// cannot both prune and publish the same record or mix scopes.
pub(crate) fn merge_input_evidence_delta(
    into: &mut CommittedInputRegistration,
    delta: CommittedInputRegistration,
) -> Result<()> {
    if !into.scopes.is_empty() && !delta.scopes.is_empty() {
        ensure!(
            delta.scopes.iter().all(|s| into.scopes.contains(s))
                && into.scopes.iter().all(|s| delta.scopes.contains(s)),
            "mixed evidence scopes"
        );
    }
    for scope in delta.scopes {
        if !into.scopes.contains(&scope) {
            into.scopes.push(scope);
        }
    }
    for (key, rev) in delta.revisions {
        ensure!(
            !into.pruned_keys.iter().any(|removed| removed == &key),
            "one evidence transaction both prunes and publishes the same record"
        );
        if let Some(index) = into.revisions.iter().position(|(old, _)| old == &key) {
            ensure!(
                into.revisions[index].1 <= rev,
                "evidence transaction delta moved backwards"
            );
            into.revisions[index] = (key, rev);
        } else {
            into.revisions.push((key, rev));
        }
    }
    for key in delta.pruned_keys {
        ensure!(
            !into
                .revisions
                .iter()
                .any(|(published, _)| published == &key),
            "one evidence transaction both publishes and prunes the same record"
        );
        if !into.pruned_keys.contains(&key) {
            into.pruned_keys.push(key);
        }
    }
    for brief in delta.observer_briefs {
        if let Some(slot) = into
            .observer_briefs
            .iter_mut()
            .find(|existing| existing.id == brief.id)
        {
            *slot = brief;
        } else {
            into.observer_briefs.push(brief);
        }
    }
    for (work_item_id, record) in delta.observer_work_executions {
        if let Some((_, slot)) = into
            .observer_work_executions
            .iter_mut()
            .find(|(existing_id, _)| existing_id == &work_item_id)
        {
            *slot = record;
        } else {
            into.observer_work_executions.push((work_item_id, record));
        }
    }
    into.execution_partition_initialized |= delta.execution_partition_initialized;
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
