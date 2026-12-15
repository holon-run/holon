//! Explicit inactive-instance query; qualification never activates a Runtime.
use super::*;

pub(crate) enum ColdSchedulingQuery {
    Current(Box<SchedulingCurrentSnapshot>),
    ProvenEmptyNoState {
        identity: crate::types::AgentIdentityRecord,
    },
}
pub(crate) fn load_cold_scheduling_query_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ColdSchedulingQuery> {
    let has_state: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1)",
        [&scope.agent_id],
        |row| row.get(0),
    )?;
    if has_state {
        return Ok(ColdSchedulingQuery::Current(Box::new(
            super::load_scheduling_domain_snapshot_tx(tx, scope, request, ledger)?
                .require_current()?,
        )));
    }
    // The no-State branch only proves original emptiness; it writes no aliases.
    prepare_cold_scheduling_query_tx(tx, scope, request, ledger)
}

pub(crate) fn prepare_cold_scheduling_query_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ColdSchedulingQuery> {
    cold_query_tx(
        tx,
        scope,
        request,
        ledger,
        loader::SchedulingLoadMode::Publish,
    )
}

pub(in crate::runtime_db) fn observe_cold_scheduling_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ColdSchedulingQuery> {
    cold_query_tx(
        tx,
        scope,
        request,
        ledger,
        loader::SchedulingLoadMode::Observe,
    )
}

fn cold_query_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    mode: loader::SchedulingLoadMode<'_>,
) -> Result<ColdSchedulingQuery> {
    let identity = loader::scope_identity(
        tx,
        scope,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )?
    .ok_or(SchedulingSnapshotError::RetiredScope)?;
    let has_state: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1)",
        [&scope.agent_id],
        |row| row.get(0),
    )?;
    if has_state {
        // Only the standalone prepare entry owns first publication (#4708).
        let current = loader::load_with_revision(
            tx,
            scope,
            request,
            ledger,
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
            mode,
            None,
            None,
        )?
        .require_current()?;
        return Ok(ColdSchedulingQuery::Current(Box::new(current)));
    }
    // A missing State permits an empty result only when no canonical
    // Scheduling evidence exists. The legacy-import seal still applies.
    ensure_sealed_tx(tx, scope)?;
    let empty: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM timers WHERE agent_id=?1)
          AND NOT EXISTS(SELECT 1 FROM external_triggers WHERE target_agent_id=?1)
          AND NOT EXISTS(SELECT 1 FROM timer_wakes w
            LEFT JOIN timers t ON t.timer_id=w.timer_id
            LEFT JOIN messages m ON m.message_id=w.message_id
            WHERE t.agent_id=?1 OR m.agent_id=?1)
          AND NOT EXISTS(SELECT 1 FROM scheduling_domain_current WHERE agent_id=?1 AND identity_incarnation=?2)
          AND NOT EXISTS(SELECT 1 FROM scheduling_prune_tombstones WHERE agent_id=?1)",
        params![scope.agent_id, scope.identity_incarnation], |row|row.get(0))?;
    ensure!(empty, SchedulingReadError::IncompleteLive);
    Ok(ColdSchedulingQuery::ProvenEmptyNoState { identity })
}

/// A cold Host may still own a previously published ready root. Read only its
/// State/identity header; selected Scheduling remains that root's pure capture.
pub(crate) fn read_cold_scheduling_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _request: &SchedulingDomainLoadRequest,
    _ledger: &InputEvidenceBudgetLedger,
) -> Result<ContextScopeFacts> {
    loader::scope_facts(
        tx,
        scope,
        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
    )?
    .ok_or_else(|| SchedulingSnapshotError::RetiredScope.into())
}
