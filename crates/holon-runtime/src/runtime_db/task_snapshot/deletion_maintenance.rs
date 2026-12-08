//! Original unloaded deletion jobs may maintain existing Task qualification only.
use super::*;
use crate::{
    runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    runtime_db::RuntimeDb,
    types::{
        AgentDeletionJob, AgentDeletionMode, AgentDeletionPhase, AgentDeletionStatus,
        AgentIdentityRecord, TaskStatus,
    },
};
use chrono::{DateTime, Utc};

const BATCH: usize = 128;
const ACTIVE: &str = "status IN ('queued','running','cancelling')";

/// Only IDs; no body, resident root, or permission to create a Task.
pub(crate) struct DeletionTaskBatch {
    pub(crate) ids: Vec<String>,
}
pub(crate) struct DeletionTaskAck {
    pub(crate) changed: bool,
}
fn validate_job(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    expected: &AgentDeletionJob,
) -> Result<AgentIdentityRecord> {
    ensure!(
        !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
        "invalid deletion Task scope"
    );
    let (id,agent,status,phase,raw):(String,String,String,String,String)=tx.query_row(
        "SELECT deletion_id,agent_id,status,phase,payload_json FROM agent_deletion_jobs WHERE deletion_id=?1",
        [&expected.deletion_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let actual: AgentDeletionJob = serde_json::from_str(&raw)?;
    ensure!(
        actual == *expected
            && id == actual.deletion_id
            && agent == actual.agent_id
            && agent == scope.agent_id
            && status == "running"
            && actual.status == AgentDeletionStatus::Running
            && phase == "quiesce"
            && actual.phase == AgentDeletionPhase::Quiesce
            && actual.mode != AgentDeletionMode::ParentCleanup,
        "original deletion Task job changed or is not Quiesce"
    );
    let (agent, status, raw): (String, String, String) = tx.query_row(
        "SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",
        [&scope.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let identity = repositories::decode_agent_identity_payload(&raw)?;
    ensure!(
        agent == scope.agent_id
            && identity.agent_id == agent
            && identity.incarnation == scope.identity_incarnation
            && identity.incarnation > 0
            && serde_json::to_value(&identity.status)?.as_str() == Some(status.as_str()),
        "deletion Task identity/incarnation differs"
    );
    ensure!(
        matches!(
            (&identity.status, &actual.mode),
            (AgentRegistryStatus::Deleting, AgentDeletionMode::Delete)
                | (
                    AgentRegistryStatus::Deleted,
                    AgentDeletionMode::CleanupRepair
                )
        ),
        "deletion Task job has no retired cleanup authority"
    );
    Ok(identity)
}
impl RuntimeDb {
    /// Scope discovery is metadata only.
    pub(crate) fn deletion_task_scope_with_budget(
        &self,
        agent_id: &str,
        _ledger: &InputEvidenceBudgetLedger,
    ) -> Result<InputEvidenceScope> {
        self.transaction(|tx| {
            // Only a scalar is returned; no identity/State body is decoded here.
            let incarnation: Option<u64>=tx.query_row(
                "SELECT CASE WHEN json_valid(payload_json) THEN CASE WHEN json_extract(payload_json,'$.agent_id')=agent_id AND json_extract(payload_json,'$.status')=status THEN CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' AND json_extract(payload_json,'$.incarnation')>0 THEN json_extract(payload_json,'$.incarnation') END END END FROM agent_identities WHERE agent_id=?1", [agent_id], |row|row.get(0))?;
            Ok(InputEvidenceScope {
                agent_id: agent_id.into(),
                identity_incarnation: incarnation
                    .context("deletion Task scope header is invalid")?,
            })
        })
    }
    pub(crate) fn deletion_task_batch(
        &self,
        scope: &InputEvidenceScope,
        job: &AgentDeletionJob,
        _ledger: &InputEvidenceBudgetLedger,
    ) -> Result<DeletionTaskBatch> {
        self.transaction(|tx| {
            validate_job(tx, scope, job)?;
            let mut query = tx.prepare(&format!(
                "SELECT task_id FROM tasks WHERE owner_agent_id=?1 AND {ACTIVE} ORDER BY task_id LIMIT {BATCH}"
            ))?;
            let ids = query
                .query_map([&scope.agent_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(DeletionTaskBatch { ids })
        })
    }
    /// The original raw cancellation remains one transaction per Task. There is
    /// no State creation, Ready snapshot, new Result, or new qualification.
    pub(crate) fn cancel_task_for_deletion(
        &self,
        scope: &InputEvidenceScope,
        job: &AgentDeletionJob,
        task_id: &str,
        now: DateTime<Utc>,
        _ledger: &InputEvidenceBudgetLedger,
    ) -> Result<(DeletionTaskAck, AgentIdentityRecord)> {
        self.transaction(|tx| {
            let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, task_id)]);
            let identity = validate_job(tx, scope, job)?;
            let proof = if identity.status == AgentRegistryStatus::Deleting {
                Some(prepare_existing_task_maintenance_tx(tx, scope, &keys)?)
            } else {
                None
            };
            let before = match &proof {
                Some(proof) => proof.before[&TaskKey::new(TaskFamily::Task, task_id)]
                    .before
                    .clone(),
                None => stored_on(
                    tx,
                    &scope.agent_id,
                    &TaskKey::new(TaskFamily::Task, task_id),
                )?,
            };
            let mut changed = false;
            if let Some(before) = before {
                let CanonicalTaskFact::Task(mut task) = before.fact else {
                    unreachable!()
                };
                if repositories::is_active_task_status(&task.status) {
                    task.status = TaskStatus::Cancelled;
                    task.updated_at = now;
                    changed = repositories::upsert_task_tx(tx, &task)?;
                    ensure!(
                        changed,
                        "original deletion Task cancellation did not advance its active row"
                    );
                }
            }
            if let Some(proof) = proof {
                let actual = if changed { keys } else { BTreeSet::new() };
                register_existing_task_maintenance_tx(tx, proof, &actual)?;
            }
            // Deleted CleanupRepair deliberately leaves the retired aliases and
            // namespace untouched. It has no path to successor qualification.
            Ok((DeletionTaskAck { changed }, identity))
        })
    }
}
