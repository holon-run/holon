//! Finite original transaction proof. Business commands retain their own fences.
use super::*;
use crate::types::AgentState;
#[path = "trigger_observation.rs"]
mod trigger_observation;
pub(crate) use trigger_observation::ExternalTriggerWriterObservation;
#[path = "maintenance.rs"]
mod maintenance;
pub(crate) use maintenance::{
    prepare_bootstrap_wake_normalization_tx, prepare_existing_scheduling_maintenance_tx,
    register_existing_scheduling_cleanup_tx, register_existing_scheduling_maintenance_tx,
    ExistingSchedulingMaintenanceProof, SchedulingMaintenanceAck, SchedulingScopeInvalidation,
};

pub(crate) struct SchedulingWriteProof<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: InputEvidenceScope,
    state_before: Option<AgentState>,
    base_revision: u64,
    original_recovery: bool,
    had_coverage: bool,
    before: BTreeMap<SchedulingKey, Option<stored::StoredScheduling>>,
    material_bytes: usize,
    material_records: usize,
    guards: Vec<Arc<BudgetViewGuard>>,
    ledger: InputEvidenceBudgetLedger,
    // Existing-only maintenance has its own preparation boundary.
    preparation_phase: Option<crate::diagnostics::resource_io::ResourceReadMaterial>,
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
        let bytes = request.byte_limit;
        let records = request.record_limit;
        Ok(SchedulingDomainLoadRequest {
            // This view is only an allowance for frozen external material.
            // The original finalizer still uses its full original selector.
            capture: SchedulingCaptureRequest::current(),
            byte_limit: bytes,
            record_limit: records,
        })
    }
    pub(crate) fn absorb_material(
        &mut self,
        bytes: usize,
        records: usize,
        request: &SchedulingDomainLoadRequest,
    ) -> Result<()> {
        self.material_bytes = self
            .material_bytes
            .checked_add(bytes)
            .context("Scheduling external bytes overflow")?;
        self.material_records = self
            .material_records
            .checked_add(records)
            .context("Scheduling external count overflow")?;
        observe_material(self.material_records, self.material_bytes, request)
    }
}
#[derive(Debug)]
pub(crate) struct CommittedSchedulingFacts {
    pub delta: CommittedSchedulingDelta,
    // Original pending-source metadata; Queue/Input ACK owns live source installation.
    pub _input_roots: BTreeSet<InputEvidenceKey>,
    pub requires_prepared_domain: bool,
    guards: Vec<Arc<BudgetViewGuard>>,
}
impl CommittedSchedulingFacts {
    pub(crate) fn take_budget_views(&mut self) -> Vec<Arc<BudgetViewGuard>> {
        std::mem::take(&mut self.guards)
    }
    pub(crate) fn append_budget_views(&mut self, guards: Vec<Arc<BudgetViewGuard>>) {
        self.guards.extend(guards);
    }
}
pub(crate) fn prepare_scheduling_write_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    prepare(tx, scope, keys, request, ledger, false, None)
}
pub(crate) fn prepare_scheduling_write_with_memory_budget_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    prepare(tx, scope, keys, request, ledger, false, memory)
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
    prepare(tx, scope, keys, request, ledger, true, None)
}
fn prepare<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    original_recovery: bool,
    memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<SchedulingWriteProof<'tx, 'conn>> {
    let phase =
        crate::diagnostics::resource_io::ResourceReadMaterial::current_or_new(ledger, scope)?;
    let _resource_io = phase.enter();
    let mut material = Material::new(scope, request, ledger);
    material.memory_budget = memory;
    material.charge(
        usize::try_from(serialized_bytes(&(scope, keys))?)?,
        keys.len()
            .checked_add(1)
            .context("Scheduling proof selector count overflow")?,
    )?;
    let facts = loader::scope_facts(tx, scope, &mut material, original_recovery)?
        .context(SchedulingSnapshotError::RetiredScope)?;
    let current = loader::current(tx, scope, &mut material)?;
    let revision = current.as_ref().map_or(1, |c| c.revision);
    let mut before = BTreeMap::new();
    observe_keys(
        tx,
        scope,
        keys,
        original_recovery,
        &mut material,
        &mut before,
    )?;
    Ok(SchedulingWriteProof {
        tx,
        scope: scope.clone(),
        state_before: facts.into_owned_state()?,
        base_revision: revision,
        original_recovery,
        had_coverage: current.is_some(),
        before,
        material_bytes: material.bytes,
        material_records: material.records,
        guards: material.guards,
        ledger: ledger.clone(),
        preparation_phase: Some(phase),
    })
}
fn observe_keys(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    original_recovery: bool,
    material: &mut Material<'_, '_>,
    before: &mut BTreeMap<SchedulingKey, Option<stored::StoredScheduling>>,
) -> Result<()> {
    for key in keys {
        if before.contains_key(key) {
            continue;
        }
        // One owned map/error key; the same branch cannot retain both.
        material.charge(usize::try_from(serialized_bytes(key)?)?, 1)?;
        if key.family == SchedulingFamily::TimerWake {
            // Two decoded Strings plus canonical re-encoding, each bounded by input.
            material.charge(
                key.id
                    .len()
                    .checked_mul(2)
                    .context("Scheduling wake proof scratch overflow")?,
                3,
            )?;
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
        let value = stored::read_stored(tx, key, &scope.agent_id, Some(material))?;
        if let Some(value) = value {
            before.insert(key.clone(), Some(value));
        } else {
            ensure!(
                !original_recovery && !stored::exists_global(tx, key)?,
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
    request: &SchedulingDomainLoadRequest,
    memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<()> {
    ensure!(
        std::ptr::eq(tx, proof.tx),
        "Scheduling reserve belongs to another transaction"
    );
    // An explicit caller phase wins; otherwise resume the proof's used allowance.
    let _resource_io =
        if crate::diagnostics::resource_io::ResourceReadMaterial::active_guard()?.is_none() {
            let phase = proof
                .preparation_phase
                .as_ref()
                .context("Scheduling reservation has no acquisition phase")?;
            phase.finish()?;
            Some(phase.enter())
        } else {
            None
        };
    let mut material = Material::new(&proof.scope, request, &proof.ledger);
    material.memory_budget = memory;
    material.bytes = proof.material_bytes;
    material.records = proof.material_records;
    material.charge(usize::try_from(serialized_bytes(keys)?)?, keys.len())?;
    let observed = observe_keys(
        tx,
        &proof.scope,
        keys,
        proof.original_recovery,
        &mut material,
        &mut proof.before,
    );
    // A failed observation may already have retained a prefix in proof.before.
    proof.material_bytes = material.bytes;
    proof.material_records = material.records;
    proof.guards.extend(material.guards);
    observed
}
pub(crate) fn register_scheduling_writes_tx(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
) -> Result<CommittedSchedulingFacts> {
    register_scheduling_writes_with_memory_budget_tx(
        tx,
        proof,
        actual_keys,
        final_state,
        request,
        None,
    )
}
pub(crate) fn register_scheduling_writes_with_memory_budget_tx(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
    memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<CommittedSchedulingFacts> {
    register_scheduling_writes_inner(tx, proof, actual_keys, final_state, request, memory, None)
}
fn register_scheduling_writes_inner(
    tx: &Transaction<'_>,
    proof: &SchedulingWriteProof<'_, '_>,
    actual_keys: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
    mut memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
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
    let phase = crate::diagnostics::resource_io::ResourceReadMaterial::current_or_new(
        &proof.ledger,
        &proof.scope,
    )?;
    let _resource_io = phase.enter();
    let mut material = Material::new(&proof.scope, request, &proof.ledger);
    material.memory_budget = memory.as_deref_mut();
    material.bytes = proof.material_bytes;
    material.records = proof.material_records;
    let scope_read =
        loader::read_scope_facts(tx, &proof.scope, &mut material, proof.original_recovery)?;
    ensure!(
        scope_read.facts().state.as_deref() == Some(final_state),
        "Scheduling final State differs from actual business ACK"
    );
    let current = loader::current(tx, &proof.scope, &mut material)?;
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
        let actual = stored::read_stored(tx, key, &proof.scope.agent_id, Some(&mut material))?;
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
    let material_bytes = material.bytes;
    let material_records = material.records;
    let material_guards = std::mem::take(&mut material.guards);
    drop(material);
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
        proof.original_recovery,
        loader::SchedulingLoadMode::Register {
            keys: &authorized_keys,
        },
        Some(revision),
        Some((material_bytes, material_records)),
        memory,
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
    selected_install(proof, snapshot, material_guards)
}

fn selected_install(
    proof: &SchedulingWriteProof<'_, '_>,
    mut snapshot: SchedulingCurrentSnapshot,
    material_guards: Vec<Arc<BudgetViewGuard>>,
) -> Result<CommittedSchedulingFacts> {
    let (coverage, records) = snapshot.resident.into_selected_install()?;
    let phase = crate::diagnostics::resource_io::ResourceReadMaterial::active_guard()?;
    let capacity = proof
        .guards
        .len()
        .checked_add(material_guards.len())
        .and_then(|n| n.checked_add(snapshot._read_material.len()))
        .and_then(|n| n.checked_add(usize::from(phase.is_some()) + 1))
        .context("Scheduling selected-install guard capacity overflow")?;
    let bytes = capacity
        .checked_mul(std::mem::size_of::<Arc<BudgetViewGuard>>())
        .and_then(|n| n.checked_add(128))
        .context("Scheduling selected-install guard bytes overflow")?;
    crate::diagnostics::resource_io::charge_owned_metadata(
        u64::try_from(bytes)?,
        capacity
            .checked_add(1)
            .context("Scheduling selected-install guard records overflow")?,
    )?;
    let mut guards = Vec::with_capacity(capacity);
    guards.extend(proof.guards.iter().cloned());
    guards.extend(material_guards);
    guards.append(&mut snapshot._read_material);
    guards.extend(phase);
    // The newly decoded allocations stay Candidate-observed until the caller's
    // whole receipt and Current publication replace this transaction carrier.
    guards.push(proof.ledger.register_scheduling_view(
        &proof.scope,
        InputMemoryCategory::Candidate,
        records.values(),
    )?);
    crate::diagnostics::resource_io::admit_cloned_value(&proof.scope)?;
    let scope = proof.scope.clone();
    let delta = CommittedSchedulingDelta {
        scope,
        base_revision: proof.base_revision,
        revision: coverage.revision,
        coverage,
        records,
    };
    Ok(CommittedSchedulingFacts {
        delta,
        _input_roots: snapshot.input_roots,
        requires_prepared_domain: true,
        guards,
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "selected_install_budget_tests.rs"]
mod selected_install_budget_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "standalone_install_budget_tests.rs"]
mod standalone_install_budget_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "proof_phase_tests.rs"]
mod proof_phase_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "observation_budget_tests.rs"]
mod observation_budget_tests;
