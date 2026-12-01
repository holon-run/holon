//! Existing canonical cleanup retains only original Scheduling membership.
use super::*;
#[path = "bootstrap_wakes.rs"]
mod bootstrap_wakes;
pub(crate) use bootstrap_wakes::prepare_bootstrap_wake_normalization_tx;

struct ExistingTarget {
    content: String,
    projection: String,
}
/// Qualification proof only. The original actor retains its business fences.
/// NoState is supported without reading State or constructing a Ready domain.
pub(crate) struct ExistingSchedulingMaintenanceProof<'tx, 'conn> {
    inner: SchedulingWriteProof<'tx, 'conn>,
    targets: BTreeMap<SchedulingKey, ExistingTarget>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchedulingScopeInvalidation {
    pub base_revision: u64,
    pub revision: u64,
}
#[derive(Debug)]
pub(crate) struct SchedulingMaintenanceAck {
    // Original validated ACK address; this sparse result cannot install Ready.
    pub _scope: InputEvidenceScope,
    pub qualified_actual_keys: BTreeSet<SchedulingKey>,
    pub invalidation: Option<SchedulingScopeInvalidation>,
    guards: Vec<Arc<BudgetViewGuard>>,
}
impl SchedulingMaintenanceAck {
    pub(crate) fn take_budget_views(&mut self) -> Vec<Arc<BudgetViewGuard>> {
        std::mem::take(&mut self.guards)
    }
}
impl ExistingSchedulingMaintenanceProof<'_, '_> {
    pub(crate) fn qualified_keys(&self) -> impl Iterator<Item = &SchedulingKey> {
        // The canonical row alone is membership authority (#4708): every
        // observed target key is qualified.
        self.targets.keys()
    }
}
pub(crate) fn prepare_existing_scheduling_maintenance_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ExistingSchedulingMaintenanceProof<'tx, 'conn>> {
    let mut material = Material::new(scope, request, ledger);
    material.charge(
        usize::try_from(serialized_bytes(&(scope, keys))?)?,
        keys.len() + 1,
    )?;
    loader::scope_identity(tx, scope, &mut material, true)?
        .context(SchedulingSnapshotError::RetiredScope)?;
    let current = loader::current(tx, scope, &mut material)?;
    let mut targets = BTreeMap::new();
    let mut before = BTreeMap::new();
    for key in keys {
        ensure!(!key.id.is_empty(), "empty existing Scheduling target");
        if key.family == SchedulingFamily::TimerWake {
            let (timer, _) = key.wake_pair()?;
            ensure!(
                keys.contains(&SchedulingKey::new(SchedulingFamily::Timer, timer)),
                "Scheduling maintenance Wake omitted its owning Timer"
            );
        }
        // The canonical row alone is the original before-state (#4708): an
        // absent ID or a foreign canonical body cannot be adopted here.
        let value = stored::read_stored(tx, key, &scope.agent_id, Some(&mut material))?
            .context("existing Scheduling maintenance target missing")?;
        targets.insert(
            key.clone(),
            ExistingTarget {
                content: value.content.clone(),
                projection: value.projection.clone(),
            },
        );
        before.insert(key.clone(), Some(value));
    }
    Ok(ExistingSchedulingMaintenanceProof {
        inner: SchedulingWriteProof {
            tx,
            scope: scope.clone(),
            state_before: None,
            base_revision: current.as_ref().map_or(1, |c| c.revision),
            original_recovery: true,
            had_coverage: current.is_some(),
            before,
            material_bytes: material.bytes,
            material_records: material.records,
            guards: material.guards,
            ledger: ledger.clone(),
            preparation_phase: None,
        },
        targets,
    })
}
struct ValidatedMaintenance {
    selected: BTreeSet<SchedulingKey>,
    changed: bool,
    current: Option<SchedulingCoverage>,
    reactivated: BTreeSet<SchedulingKey>,
}

fn validate_actual(
    tx: &Transaction<'_>,
    proof: &mut ExistingSchedulingMaintenanceProof<'_, '_>,
    actual: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
) -> Result<ValidatedMaintenance> {
    ensure!(
        std::ptr::eq(tx, proof.inner.tx),
        "Scheduling maintenance crossed transaction"
    );
    ensure!(
        actual.iter().all(|key| proof.targets.contains_key(key)),
        "Scheduling maintenance actual footprint exceeds original targets"
    );
    let mut material = Material::new(&proof.inner.scope, request, &proof.inner.ledger);
    material.bytes = proof.inner.material_bytes;
    material.records = proof.inner.material_records;
    loader::scope_identity(tx, &proof.inner.scope, &mut material, true)?
        .context(SchedulingSnapshotError::RetiredScope)?;
    let current = loader::current(tx, &proof.inner.scope, &mut material)?;
    ensure!(
        current.as_ref().map_or(1, |c| c.revision) == proof.inner.base_revision
            && current.is_some() == proof.inner.had_coverage,
        "Scheduling maintenance base coverage changed"
    );
    let mut selected = BTreeSet::new();
    let mut changed_any = false;
    let mut reactivated = BTreeSet::new();
    let mut manifests = None;
    for (key, target) in &proof.targets {
        if actual.contains(key) {
            selected.insert(key.clone());
        }
        let after = stored::read_stored(tx, key, &proof.inner.scope.agent_id, Some(&mut material))?
            .context("Scheduling maintenance cannot remove a canonical target")?;
        let changed = after.content != target.content || after.projection != target.projection;
        ensure!(
            !changed || actual.contains(key),
            "Scheduling maintenance changed an undeclared target"
        );
        if changed {
            changed_any = true;
            let before = proof.inner.before[key]
                .as_ref()
                .context("Scheduling maintenance original row missing")?;
            if !before.is_live() && after.is_live() {
                if current.as_ref().is_some_and(|coverage| {
                    coverage
                        .observations
                        .iter()
                        .any(|o| o.key == *key && o.availability == SchedulingAvailability::Pruned)
                }) {
                    continue;
                }
                let mut known = current
                    .as_ref()
                    .is_some_and(|coverage| loader::acknowledged_member(coverage, key));
                if !known {
                    if let Some(coverage) =
                        current.as_ref().filter(|c| loader::unpublished_history(c))
                    {
                        known = loader::legacy_present_member(
                            tx,
                            key,
                            Some(before),
                            coverage.revision,
                            &mut material,
                        )?;
                    }
                }
                if !known {
                    if manifests.is_none() {
                        manifests = Some(qualification::manifests(
                            tx,
                            &proof.inner.scope,
                            &mut material,
                        )?);
                    }
                    for manifest in manifests.iter().flatten().rev() {
                        material.charge(128, 0)?;
                        if qualification::fixed_digest(tx, manifest, key)?.is_some() {
                            known = true;
                            break;
                        }
                    }
                }
                if known {
                    reactivated.insert(key.clone());
                }
            }
        }
    }
    proof.inner.material_bytes = material.bytes;
    proof.inner.material_records = material.records;
    proof.inner.guards.extend(material.guards);
    Ok(ValidatedMaintenance {
        selected,
        changed: changed_any,
        current,
        reactivated,
    })
}
/// Current actor only: its actual final State and all complete live frontiers
/// are validated by the same ordinary finalizer. Raw cleanup never adds aliases.
pub(crate) fn register_existing_scheduling_cleanup_tx(
    tx: &Transaction<'_>,
    mut proof: ExistingSchedulingMaintenanceProof<'_, '_>,
    actual: &BTreeSet<SchedulingKey>,
    final_state: &AgentState,
    request: &SchedulingDomainLoadRequest,
) -> Result<CommittedSchedulingFacts> {
    let validated = validate_actual(tx, &mut proof, actual, request)?;
    register_scheduling_writes_inner(
        tx,
        &proof.inner,
        &validated.selected,
        final_state,
        request,
        None,
        validated.changed,
    )
}
/// Sparse original-scope maintenance ACK; it cannot install a Ready domain.
pub(crate) fn register_existing_scheduling_maintenance_tx(
    tx: &Transaction<'_>,
    mut proof: ExistingSchedulingMaintenanceProof<'_, '_>,
    actual: &BTreeSet<SchedulingKey>,
    request: &SchedulingDomainLoadRequest,
) -> Result<SchedulingMaintenanceAck> {
    let ValidatedMaintenance {
        selected,
        changed,
        current,
        reactivated,
    } = validate_actual(tx, &mut proof, actual, request)?;
    let mut material = Material::new(&proof.inner.scope, request, &proof.inner.ledger);
    material.bytes = proof.inner.material_bytes;
    material.records = proof.inner.material_records;
    let revision = proof
        .inner
        .base_revision
        .checked_add(u64::from(changed))
        .context("Scheduling maintenance revision overflow")?;
    let invalidation = if changed {
        invalidate_coverage_tx(
            tx,
            current,
            revision,
            reactivated,
            BTreeSet::new(),
            &mut material,
        )?;
        Some(SchedulingScopeInvalidation {
            base_revision: proof.inner.base_revision,
            revision,
        })
    } else {
        None
    };
    let mut guards = proof.inner.guards.clone();
    guards.extend(material.guards);
    Ok(SchedulingMaintenanceAck {
        _scope: proof.inner.scope.clone(),
        qualified_actual_keys: selected,
        invalidation,
        guards,
    })
}

/// A sparse ACK invalidates completeness, not membership. Only an actual
/// reactivation of a known member or a source-validated first Wake can
/// extend the live frontier.
fn invalidate_coverage_tx(
    tx: &Transaction<'_>,
    current: Option<SchedulingCoverage>,
    revision: u64,
    reactivated: BTreeSet<SchedulingKey>,
    first_wakes: BTreeSet<SchedulingKey>,
    material: &mut Material<'_, '_>,
) -> Result<()> {
    let mut coverage = current.unwrap_or_else(|| SchedulingCoverage::empty(revision));
    coverage.revision = revision;
    coverage.active_timers_complete = false;
    coverage.pending_wakes_complete = false;
    coverage.active_triggers_complete = false;
    for key in reactivated {
        match key.family {
            SchedulingFamily::Timer => coverage.active_timers.insert(key),
            SchedulingFamily::TimerWake => coverage.pending_wakes.insert(key),
            SchedulingFamily::ExternalTrigger => coverage.active_triggers.insert(key),
        };
    }
    coverage.pending_wakes.extend(first_wakes);
    material.charge(usize::try_from(serialized_bytes(&coverage)?)?, 1)?;
    tx.execute(
        "INSERT INTO scheduling_domain_current(agent_id,identity_incarnation,revision,coverage_json)
         VALUES(?1,?2,?3,?4) ON CONFLICT(agent_id,identity_incarnation)
         DO UPDATE SET revision=excluded.revision,coverage_json=excluded.coverage_json",
        params![
            material.scope.agent_id,
            material.scope.identity_incarnation,
            revision,
            serde_json::to_string(&coverage)?
        ],
    )?;
    Ok(())
}
