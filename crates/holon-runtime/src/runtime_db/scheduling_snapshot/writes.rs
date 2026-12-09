//! Finite original transaction proof. Business commands retain their own fences.
use super::*;
use crate::runtime::versioned_domain::ScopeLiveness;
use crate::types::AgentState;
#[path = "trigger_observation.rs"]
mod trigger_observation;
pub(crate) use trigger_observation::ExternalTriggerWriterObservation;
#[path = "maintenance.rs"]
mod maintenance;
pub(crate) use maintenance::{
    prepare_bootstrap_wake_normalization_tx, prepare_existing_scheduling_maintenance_tx,
    prepare_selected_wake_normalization_tx, register_existing_scheduling_cleanup_tx,
    register_existing_scheduling_maintenance_tx, ExistingSchedulingMaintenanceProof,
    SchedulingMaintenanceAck, SchedulingScopeInvalidation,
};

pub(crate) struct SchedulingWriteProof<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    state_before: Option<AgentState>,
    base_revision: u64,
    liveness: ScopeLiveness,
    had_coverage: bool,
    before: BTreeMap<SchedulingKey, Option<stored::StoredScheduling>>,
    ledger: InputEvidenceBudgetLedger,
}
impl SchedulingWriteProof<'_, '_> {
    pub(crate) fn state_before(&self) -> Result<&AgentState> {
        self.state_before
            .as_ref()
            .context("Scheduling original State missing")
    }

    pub(crate) fn fact_before(&self, key: &SchedulingKey) -> Option<&CanonicalSchedulingFact> {
        self.before
            .get(key)
            .and_then(|value| value.as_ref())
            .map(|value| &value.fact)
    }
    pub(crate) fn remaining_request(
        &self,
        request: &SchedulingDomainLoadRequest,
    ) -> Result<SchedulingDomainLoadRequest> {
        Ok(SchedulingDomainLoadRequest {
            capture: SchedulingCaptureRequest::current(),
            byte_limit: request.byte_limit,
            record_limit: request.record_limit,
        })
    }
}
#[derive(Debug)]
pub(crate) struct CommittedSchedulingFacts {
    pub delta: CommittedSchedulingDelta,
    // Original pending-source metadata; Queue/Input ACK owns live source installation.
    pub _input_roots: BTreeSet<InputEvidenceKey>,
    pub requires_prepared_domain: bool,
}
pub(crate) fn prepare_scheduling_write_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    prepare(tx, scope, keys, request, ledger, ScopeLiveness::ActiveOnly)
}
pub(crate) fn prepare_scheduling_write_with_memory_budget_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    _memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    prepare(tx, scope, keys, request, ledger, ScopeLiveness::ActiveOnly)
}
/// Only existing admitted members, with exact same-inc Deleting identity/State.
/// This is qualification maintenance, not authority for the business mutation.
pub(crate) fn prepare_original_scheduling_cleanup_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    ensure!(!keys.is_empty(), "empty original Scheduling cleanup");
    prepare(
        tx,
        scope,
        keys,
        request,
        ledger,
        ScopeLiveness::ActiveOrDeletingRecovery,
    )
}
fn prepare<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    _request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    liveness: ScopeLiveness,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    let facts =
        loader::scope_facts(tx, scope, liveness)?.context(SchedulingSnapshotError::RetiredScope)?;
    let current = loader::current(tx, scope)?;
    let revision = current.as_ref().map_or(1, |c| c.revision);
    let mut before = BTreeMap::new();
    observe_keys(tx, scope, keys, liveness, &mut before)?;
    Ok(SchedulingWriteProof {
        tx,
        scope: scope.clone(),
        state_before: facts.into_owned_state()?,
        base_revision: revision,
        liveness,
        had_coverage: current.is_some(),
        before,
        ledger: ledger.clone(),
    })
}
fn observe_keys(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    liveness: ScopeLiveness,
    before: &mut BTreeMap<SchedulingKey, Option<stored::StoredScheduling>>,
) -> Result<()> {
    for key in keys {
        if before.contains_key(key) {
            continue;
        }
        if key.family == SchedulingFamily::TimerWake {
            let (timer, _) = key.wake_pair()?;
            ensure!(
                keys.contains(&SchedulingKey::new(SchedulingFamily::Timer, timer)),
                "Scheduling Wake proof omitted its owning Timer"
            );
        }
        use ownership::Ownership;
        match ownership::ownership(tx, scope, key)? {
            Ownership::Foreign => {
                return Err(SchedulingSnapshotError::ForeignRecord(key.clone()).into())
            }
            Ownership::Pruned => anyhow::bail!("cannot write pruned Scheduling key: {key:?}"),
            _ => {}
        }
        let value = stored::read_stored(tx, key, &scope.agent_id)?;
        if let Some(value) = value {
            before.insert(key.clone(), Some(value));
        } else {
            ensure!(
                !liveness.allows_deleting_recovery() && !stored::exists_global(tx, key)?,
                SchedulingSnapshotError::NeedsPreparation(key.clone())
            );
            before.insert(key.clone(), None);
        }
    }
    Ok(())
}
/// Additional closed targets, observed before any business SQL in the same TX.
pub(crate) fn reserve_scheduling_write_keys_tx(
    tx: &Transaction<'_>,
    proof: &mut SchedulingWriteProof<'_, '_>,
    keys: &BTreeSet<SchedulingKey>,
    _request: &SchedulingDomainLoadRequest,
    _memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<()> {
    ensure!(
        std::ptr::eq(tx, proof.tx),
        "Scheduling reserve belongs to another transaction"
    );
    observe_keys(tx, &proof.scope, keys, proof.liveness, &mut proof.before)
}
pub(crate) fn register_scheduling_writes_tx(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
) -> Result<CommittedSchedulingFacts> {
    register_scheduling_writes_inner(tx, proof, actual_keys, final_state, request, None)
}
pub(crate) fn register_scheduling_writes_with_memory_budget_tx(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
    _memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<CommittedSchedulingFacts> {
    register_scheduling_writes_inner(tx, proof, actual_keys, final_state, request, None)
}
fn register_scheduling_writes_inner(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
    cleanup_qualified: Option<&BTreeSet<SchedulingKey>>,
) -> Result<CommittedSchedulingFacts> {
    ensure!(
        std::ptr::eq(tx, proof.tx),
        "Scheduling proof belongs to another transaction"
    );
    ensure!(
        final_state.id == proof.scope.agent_id
            && actual_keys.iter().all(|key| proof.before.contains_key(key)),
        "Scheduling actual footprint exceeds original proof"
    );
    let scope_read = loader::read_scope_facts(tx, &proof.scope, proof.liveness)?;
    ensure!(
        scope_read.facts().state.as_deref() == Some(final_state),
        "Scheduling final State differs from actual business ACK"
    );
    let current = loader::current(tx, &proof.scope)?;
    ensure!(
        current.as_ref().map_or(1, |c| c.revision) == proof.base_revision
            && current.is_some() == proof.had_coverage,
        SchedulingSnapshotError::RevisionMismatch {
            expected: proof.base_revision,
            actual: current.as_ref().map(|c| c.revision)
        }
    );
    let mut changed = false;
    for (key, before) in &proof.before {
        let actual = stored::read_stored(tx, key, &proof.scope.agent_id)?;
        let equal = match (before, actual.as_ref()) {
            (Some(a), Some(b)) => a.content == b.content && a.projection == b.projection,
            (None, None) => true,
            _ => false,
        };
        ensure!(
            equal || actual_keys.contains(key),
            "Scheduling business changed an undeclared actual target"
        );
        if actual_keys.contains(key) {
            ensure!(actual.is_some(),"Scheduling upsert ACK has no actual canonical row; removal needs its own maintenance actor");
            changed |= !equal;
        }
    }
    let revision = proof
        .base_revision
        .checked_add(u64::from(changed))
        .context("Scheduling revision overflow")?;
    let may_publish = |key| cleanup_qualified.is_none_or(|keys| keys.contains(key));
    for key in actual_keys.iter().filter(|key| may_publish(key)) {
        ownership::publish_owned(tx, &proof.scope, key, revision)?;
    }
    // Cleanup validates raw business changes above, but only previously
    // published keys may enter its Scheduling coverage or selected install.
    let authorized_keys = proof
        .before
        .keys()
        .filter(|key| may_publish(key))
        .cloned()
        .collect();
    let snapshot = loader::load_with_revision(
        tx,
        &proof.scope,
        request,
        &proof.ledger,
        proof.liveness,
        loader::SchedulingLoadMode::Register {
            keys: &authorized_keys,
        },
        Some(revision),
        Some(scope_read),
    )?
    .require_current()?;
    // Minimal closed loop (#4708): the write transaction publishes the
    // integer domain revision plus its rebuilt coverage snapshot; the
    // per-record shadow ledger is no longer maintained.
    tx.execute(
        "INSERT INTO scheduling_domain_current(agent_id,identity_incarnation,revision,coverage_json) VALUES(?1,?2,?3,?4) ON CONFLICT(agent_id,identity_incarnation) DO UPDATE SET revision=excluded.revision,coverage_json=excluded.coverage_json",
        params![
            proof.scope.agent_id,
            proof.scope.identity_incarnation,
            revision,
            serde_json::to_string(&snapshot.resident.coverage())?
        ],
    )?;
    selected_install(proof, snapshot)
}

fn selected_install(
    proof: &SchedulingWriteProof<'_, '_>,
    snapshot: SchedulingCurrentSnapshot,
) -> Result<CommittedSchedulingFacts> {
    let (coverage, records) = snapshot.resident.into_selected_install()?;
    let delta = CommittedSchedulingDelta {
        scope: proof.scope.clone(),
        base_revision: proof.base_revision,
        revision: coverage.revision,
        coverage,
        records,
    };
    Ok(CommittedSchedulingFacts {
        delta,
        _input_roots: snapshot.input_roots,
        requires_prepared_domain: true,
    })
}
