//! Offline repairs refresh only the finite evidence already qualified before
//! their original SQL transaction. The borrowed lock excludes resident owners.
use super::*;
use crate::domain::execution_protocol::{ExecutionProtocolCommand, WorkItemExecutionRecord};
use crate::runtime_db::{RuntimeDb, RuntimeDbLock};
use std::path::{Path, PathBuf};

/// Capability for an offline caller that holds the configured maintenance lock.
/// This borrow must enclose every original canonical repair transaction.
pub struct OfflineInputMaintenance<'a> {
    database: PathBuf,
    _lease: &'a RuntimeDbLock,
}
impl<'a> OfflineInputMaintenance<'a> {
    pub fn for_database(
        db: &RuntimeDb,
        lease: &'a RuntimeDbLock,
        expected_maintenance_path: &Path,
    ) -> Result<Self> {
        ensure!(
            lease.path() == expected_maintenance_path,
            "offline input maintenance lease path mismatch"
        );
        Ok(Self {
            database: db.path().to_owned(),
            _lease: lease,
        })
    }
    pub(in crate::runtime_db) fn validate_database(&self, db: &RuntimeDb) -> Result<()> {
        ensure!(
            self.database == db.path(),
            "offline input maintenance database mismatch"
        );
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("qualified offline input repair requires the configured maintenance lease for {0}")]
pub struct NeedsOfflineInputMaintenance(pub String);

pub(crate) struct PreparedOfflineInputRepair {
    agent: String,
    role: RepairRole,
    allowed: BTreeSet<Key>,
}
enum RepairRole {
    Current(InputEvidenceScope, ExistingAdmissionInputProof),
    Unqualified,
}

/// An identity or same-name historical row is not a binding. The offline
/// business repair can still run, but cannot publish InputEvidence for it.
fn bound_repair_identity_tx(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<Option<AgentIdentityRecord>> {
    // The retired scheduler command must be able to clear v46/v47 blockers
    // before installing the later migrations. That repair cannot publish
    // canonical InputEvidence on a database that has not installed v130.
    if !native_birth::installed(tx)? {
        return Ok(None);
    }
    let Some(identity) = ContextDurableRead::new(tx, agent).identity_fact()? else {
        return Ok(None);
    };
    ensure!(
        identity.agent_id == agent && identity.incarnation > 0,
        "offline input identity differs from canonical namespace"
    );
    if identity.status == AgentRegistryStatus::Deleted {
        return Ok(None);
    }
    let bound: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_episode_continuity
         WHERE agent_id=?1 AND identity_incarnation=?2 AND policy_version=1)",
        params![agent, identity.incarnation],
        |r| r.get(0),
    )?;
    Ok(bound.then_some(identity))
}

/// Called before canonical writes, using only the original finite writer keys.
/// Outcome keys may be new; only an actual recovery command with an already
/// qualified predecessor can authorize those derived records.
pub(crate) fn prepare_offline_input_repair_tx(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    agent: &str,
    keys: &[Key],
    commands: &[ExecutionProtocolCommand],
    authority: Option<&OfflineInputMaintenance<'_>>,
) -> Result<PreparedOfflineInputRepair> {
    prepare_offline_input_repair_with_retired_work_tx(
        tx, db, agent, keys, commands, authority, None,
    )
}

fn prepare_offline_input_repair_with_retired_work_tx(
    tx: &Transaction<'_>,
    db: &RuntimeDb,
    agent: &str,
    keys: &[Key],
    commands: &[ExecutionProtocolCommand],
    authority: Option<&OfflineInputMaintenance<'_>>,
    retired_work: Option<&BTreeMap<String, WorkItemExecutionRecord>>,
) -> Result<PreparedOfflineInputRepair> {
    if let Some(authority) = authority {
        authority.validate_database(db)?;
    }
    let absent = || PreparedOfflineInputRepair {
        agent: agent.into(),
        role: RepairRole::Unqualified,
        allowed: BTreeSet::new(),
    };
    let Some(identity) = bound_repair_identity_tx(tx, agent)? else {
        return Ok(absent());
    };
    let scope = InputEvidenceScope {
        agent_id: agent.into(),
        identity_incarnation: identity.incarnation,
    };
    // Include same-incarnation Deleting, but never a predecessor's rows.
    require_original_input_recovery_scope(tx, &scope)?;
    let binding = binding_on(tx, &scope)?;
    let mut selected = BTreeSet::new();
    let mut bytes = 0;
    extend_metadata_selection(&mut selected, &mut bytes, keys.iter().cloned())?;
    let mut existing_records = Vec::new();
    for key in &selected {
        // Inspect before-images only for relationship discovery. An unowned
        // target can affect an owned alias but cannot itself become a root.
        if let Some(record) = retired_work
            .filter(|_| key.family == Family::WorkExecution)
            .and_then(|work| work.get(&key.id))
        {
            existing_records.push(CanonicalInputEvidence::WorkExecution {
                work_item_id: key.id.clone(),
                record: record.clone(),
            });
        } else if let Some(payload) = payload_on(tx, agent, key)? {
            existing_records.push(decode_canonical_on(tx, agent, key, &payload)?);
        }
    }
    let related = affected_projection_keys_for_agent_tx(tx, agent, &existing_records)?;
    extend_metadata_selection(&mut selected, &mut bytes, related)?;
    let mut roots = BTreeSet::new();
    for key in &selected {
        if is_existing_member_on(tx, &scope, &binding, key)? {
            roots.insert(key.clone());
        }
    }
    if roots.is_empty() {
        return Ok(absent());
    }
    if authority.is_none() {
        return Err(NeedsOfflineInputMaintenance(agent.into()).into());
    }
    let derived = derived_outcomes(commands, &roots);
    let mut allowed: BTreeSet<Key> = roots.union(&derived).cloned().collect();
    // The caller cannot smuggle an unrelated derived ID into the exact readback.
    allowed.retain(|key| selected.contains(key));
    let proof = ExistingAdmissionInputProof::prepare_tx(tx, &scope, roots, derived)?;
    Ok(PreparedOfflineInputRepair {
        agent: agent.into(),
        role: RepairRole::Current(scope, proof),
        allowed,
    })
}
fn derived_outcomes(commands: &[ExecutionProtocolCommand], roots: &BTreeSet<Key>) -> BTreeSet<Key> {
    commands
        .iter()
        .filter_map(|command| {
            let (attempt, outcome) = match command {
                ExecutionProtocolCommand::Interrupt(x) => (&x.attempt_id, &x.outcome_id),
                ExecutionProtocolCommand::RecoverInterruptedTaskResultClaim(x) => {
                    (&x.attempt_id, &x.outcome_id)
                }
                ExecutionProtocolCommand::RecoverUnadvancedTaskResultClaim(x) => {
                    (&x.attempt_id, &x.outcome_id)
                }
                _ => return None,
            };
            roots
                .contains(&Key::new(Family::Attempt, attempt))
                .then(|| Key::new(Family::Outcome, outcome))
        })
        .collect()
}
impl PreparedOfflineInputRepair {
    /// Exact readback and qualification share the caller's still-open original TX.
    pub(crate) fn finish_tx(
        self,
        tx: &Transaction<'_>,
    ) -> Result<crate::runtime::resident_input_evidence::CommittedInputRegistration> {
        let records = self
            .allowed
            .iter()
            .map(|key| {
                let payload = payload_on(tx, &self.agent, key)?
                    .context("offline repair canonical ACK row missing")?;
                decode_canonical_on(tx, &self.agent, key, &payload)
            })
            .collect::<Result<Vec<_>>>()?;
        match self.role {
            RepairRole::Current(scope, proof) => {
                register_committed_cleanup_input_evidence_tx(tx, &scope, &records, &proof)
            }
            RepairRole::Unqualified => Ok(Default::default()),
        }
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "input_evidence_maintenance_tests.rs"]
mod tests;

#[path = "input_evidence_maintenance_fallback.rs"]
pub(crate) mod fallback;
