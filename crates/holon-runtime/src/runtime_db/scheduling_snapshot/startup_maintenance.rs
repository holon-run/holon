//! Original exclusive startup transaction; no ordinary read or new admission.
use super::*;
use crate::runtime_db::{
    input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery,
    transitions::StartupInputRecoveryScope,
};
use crate::types::{AgentState, AgentStatus};

// Same original business predicates, restricted to the live Wait references.
// Foreign bodies cannot influence the old same-agent match and are not decoded.
// DISTINCT keeps shared dependencies single-charge. CROSS JOIN keeps the wait
// keys on the outside of SQLite's lookup loop even without planner statistics.
pub(in crate::runtime_db) const WAIT_TASK_POOL: &str = "
    SELECT t.payload_json FROM (
        SELECT DISTINCT w.agent_id, json_extract(s.value, '$.task_id') AS task_id
        FROM wait_conditions w, json_each(w.wake_sources_json) s
        WHERE w.status IN ('active', 'triggered')
          AND json_extract(s.value, '$.kind') = 'task_result'
    ) k CROSS JOIN tasks t
    WHERE t.task_id = k.task_id AND t.owner_agent_id = k.agent_id";
pub(in crate::runtime_db) const WAIT_TRIGGER_POOL: &str = "
    SELECT t.payload_json FROM (
        SELECT DISTINCT w.agent_id, json_extract(s.value, '$.external_trigger_id') AS trigger_id
        FROM wait_conditions w, json_each(w.wake_sources_json) s
        WHERE w.status IN ('active', 'triggered')
          AND json_extract(s.value, '$.kind') = 'external_ingress'
    ) k CROSS JOIN external_triggers t
    WHERE t.external_trigger_id = k.trigger_id AND t.target_agent_id = k.agent_id";
pub(in crate::runtime_db) const WAIT_TIMER_POOL: &str = "
    SELECT t.payload_json FROM (
        SELECT DISTINCT agent_id, subject_ref FROM wait_conditions
        WHERE status IN ('active', 'triggered') AND kind = 'timer'
    ) k CROSS JOIN timers t
    WHERE t.timer_id = k.subject_ref AND t.agent_id = k.agent_id";
struct ScopeMaterial {
    accounting: InputEvidenceScope,
    identity: Option<Arc<crate::types::AgentIdentityRecord>>,
    request: SchedulingDomainLoadRequest,
}
pub(crate) struct StartupSchedulingMaterial {
    scopes: BTreeMap<String, ScopeMaterial>,
}
pub(crate) struct StartupSchedulingAck {
    pub identities: BTreeMap<String, Option<Arc<crate::types::AgentIdentityRecord>>>,
    // Original ACK provenance; durable invalidation is already committed, not a Ready install.
    pub _invalidations: BTreeMap<String, SchedulingScopeInvalidation>,
}
enum Cleanup<'tx, 'conn> {
    Bound(ExistingSchedulingMaintenanceProof<'tx, 'conn>),
    Retired,
}
pub(in crate::runtime_db) struct StartupSchedulingCleanup<'tx, 'conn> {
    proofs: BTreeMap<String, Cleanup<'tx, 'conn>>,
    material: StartupSchedulingMaterial,
}
impl StartupSchedulingMaterial {
    /// Called before the original actor decodes State/Wait/dependency bodies.
    /// Accounting scopes are held reservation addresses, never unbound authority.
    pub(crate) fn prepare_tx(
        tx: &Transaction<'_>,
        scopes: &[StartupInputRecoveryScope],
        accounting: &[InputEvidenceScope],
        request: &SchedulingDomainLoadRequest,
        _ledger: &InputEvidenceBudgetLedger,
        admission: &ExclusiveStartupInputRecovery<'_>,
    ) -> Result<Self> {
        admission.validate_transaction(tx)?;
        ensure!(
            scopes.len() == accounting.len(),
            "startup Scheduling reservation group differs"
        );
        let mut out = BTreeMap::new();
        let mut covered_states = 0usize;
        let mut covered_waits = 0usize;
        for authority in scopes {
            let agent = authority.agent_id();
            let account = accounting
                .iter()
                .find(|s| s.agent_id == agent)
                .context("startup Scheduling missing accounting reservation")?;
            ensure!(
                account.identity_incarnation > 0 && !out.contains_key(agent),
                "duplicate/invalid startup Scheduling reservation"
            );
            let identity = match authority {
                StartupInputRecoveryScope::Current(scope) => {
                    ensure!(
                        scope == account,
                        "startup Scheduling current reservation differs"
                    );
                    Some(Arc::new(
                        loader::scope_identity(
                            tx,
                            scope,
                            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                        )?
                        .context(SchedulingSnapshotError::RetiredScope)?,
                    ))
                }
                StartupInputRecoveryScope::Retired {
                    identity_incarnation,
                    status,
                    ..
                } => {
                    ensure!(
                        *identity_incarnation == account.identity_incarnation
                            && *status != AgentRegistryStatus::Active,
                        "startup Scheduling retired reservation differs"
                    );
                    let (id, normalized, raw): (String, String, String) = tx.query_row(
                        "SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",
                        [agent],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                    let identity = repositories::decode_agent_identity_payload(&raw)?;
                    ensure!(
                        id == agent
                            && identity.agent_id == agent
                            && identity.incarnation == *identity_incarnation
                            && identity.status == *status
                            && serde_json::to_value(status)?.as_str() == Some(normalized.as_str()),
                        "startup Scheduling retired identity changed"
                    );
                    Some(Arc::new(identity))
                }
            };
            let waits: usize = tx.query_row(
                "SELECT COUNT(*) FROM wait_conditions WHERE agent_id=?1 AND status IN ('active','triggered')",
                [agent],
                |r| r.get(0),
            )?;
            covered_waits += waits;
            let states: usize = tx.query_row(
                "SELECT COUNT(*) FROM agent_states WHERE agent_id=?1",
                [agent],
                |r| r.get(0),
            )?;
            covered_states += states;
            out.insert(
                agent.to_owned(),
                ScopeMaterial {
                    accounting: account.clone(),
                    identity,
                    request: request.clone(),
                },
            );
        }
        let (states, waits): (usize, usize) = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM agent_states),(SELECT COUNT(*) FROM wait_conditions WHERE status IN ('active','triggered'))",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            states == covered_states && waits == covered_waits,
            "startup Scheduling has an unreserved State/Wait scope"
        );
        Ok(Self { scopes: out })
    }
    pub(in crate::runtime_db) fn prepare_stopped_tx<'tx, 'conn>(
        self,
        tx: &'tx Transaction<'conn>,
        states: &BTreeMap<String, AgentState>,
        scopes: &[StartupInputRecoveryScope],
        ledger: &InputEvidenceBudgetLedger,
        admission: &ExclusiveStartupInputRecovery<'_>,
    ) -> Result<StartupSchedulingCleanup<'tx, 'conn>> {
        let mut proofs = BTreeMap::new();
        for state in states.values().filter(|s| s.status == AgentStatus::Stopped) {
            let authority = scopes
                .iter()
                .find(|s| s.agent_id() == state.id)
                .context("unreserved stopped Scheduling scope")?;
            let slot = self
                .scopes
                .get(&state.id)
                .context("unbudgeted stopped Scheduling scope")?;
            let mut statement = tx.prepare("SELECT 'timer',timer_id FROM timers WHERE agent_id=?1 AND status IN ('active','paused') UNION ALL SELECT 'timer_wake',json_array(w.timer_id,w.message_id) FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id WHERE t.agent_id=?1 AND t.status IN ('active','paused') AND w.status='pending'")?;
            let keys = statement
                .query_map([&state.id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .map(|r| {
                    let (family, id) = r?;
                    Ok(SchedulingKey::new(
                        if family == "timer" {
                            SchedulingFamily::Timer
                        } else {
                            SchedulingFamily::TimerWake
                        },
                        id,
                    ))
                })
                .collect::<Result<BTreeSet<_>>>()?;
            let proof = match authority {
                StartupInputRecoveryScope::Current(scope) => {
                    Cleanup::Bound(prepare_existing_scheduling_maintenance_tx(
                        tx,
                        scope,
                        &keys,
                        &slot.request,
                        ledger,
                    )?)
                }
                StartupInputRecoveryScope::Retired {
                    status: AgentRegistryStatus::Deleting,
                    ..
                } => Cleanup::Bound(prepare_existing_scheduling_maintenance_tx(
                    tx,
                    &slot.accounting,
                    &keys,
                    &slot.request,
                    ledger,
                )?),
                StartupInputRecoveryScope::Retired { .. } => Cleanup::Retired,
            };
            let _ = admission;
            proofs.insert(state.id.clone(), proof);
        }
        Ok(StartupSchedulingCleanup {
            proofs,
            material: self,
        })
    }
}
impl StartupSchedulingCleanup<'_, '_> {
    pub(in crate::runtime_db) fn finish_tx(
        self,
        tx: &Transaction<'_>,
        actual: &BTreeMap<String, repositories::TimerCancellationWrites>,
        _ledger: &InputEvidenceBudgetLedger,
        admission: &ExclusiveStartupInputRecovery<'_>,
    ) -> Result<StartupSchedulingAck> {
        admission.validate_transaction(tx)?;
        ensure!(
            actual.keys().all(|agent| self.proofs.contains_key(agent)),
            "startup Scheduling unprepared actual owner"
        );
        let mut invalidations = BTreeMap::new();
        for (agent, proof) in self.proofs {
            let slot = self
                .material
                .scopes
                .get(&agent)
                .context("startup Scheduling material missing")?;
            let writes = actual
                .get(&agent)
                .context("startup Scheduling actual ACK missing")?;
            let keys = writes
                .timer_ids
                .iter()
                .map(|id| SchedulingKey::new(SchedulingFamily::Timer, id))
                .chain(
                    writes
                        .wake_pairs
                        .iter()
                        .map(|(timer, message)| SchedulingKey::wake(timer, message)),
                )
                .collect::<BTreeSet<_>>();
            match proof {
                Cleanup::Bound(proof) => {
                    let mut ack = register_existing_scheduling_maintenance_tx(
                        tx,
                        proof,
                        &keys,
                        &slot.request,
                    )?;
                    if let Some(value) = ack.invalidation.take() {
                        invalidations.insert(agent, value);
                    }
                }
                Cleanup::Retired => {}
            }
        }
        let identities = self
            .material
            .scopes
            .iter()
            .map(|(agent, slot)| (agent.clone(), slot.identity.clone()))
            .collect();
        Ok(StartupSchedulingAck {
            identities,
            _invalidations: invalidations,
        })
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "startup_maintenance_tests.rs"]
mod tests;
