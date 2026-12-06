//! Shared original read-only Task/Input scope checks; it grants no writer authority.
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;

pub(in crate::runtime_db) struct TaskInputReadAuthorization<'a, 'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    scope: &'a InputEvidenceScope,
    seed: Option<String>,
    pub(super) material: read_preparation::TaskReadMaterial<'a>,
}

pub(super) fn prepare_task_input_read_base_tx<'a, 'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    scope: &'a InputEvidenceScope,
    expected_state: &AgentState,
    revision: u64,
    key: &TaskKey,
    task: Option<&QualifiedTaskFact>,
    source: Option<&TaskOutputSourceHead>,
    request: &'a TaskDomainLoadRequest,
    ledger: &'a InputEvidenceBudgetLedger,
) -> Result<TaskInputReadAuthorization<'a, 'tx, 'conn>> {
    ensure!(
        key.family == TaskFamily::Task && expected_state.id == scope.agent_id,
        "Task/Input readonly original scope differs"
    );
    let mut material = read_preparation::TaskReadMaterial::new(scope, request, Some(ledger));
    material.charge_ids(
        read_preparation::encoded_metadata_bytes(&(key, task.map(|task| &task.locator), source))?
            + 512,
        8,
    )?;
    let identity_bytes: usize = tx.query_row("SELECT COALESCE((SELECT length(CAST(agent_id AS BLOB))+length(CAST(status AS BLOB))+length(CAST(payload_json AS BLOB)) FROM agent_identities WHERE agent_id=?1),0)", [&scope.agent_id], |row| row.get(0))?;
    material.charge_record_address(0, identity_bytes)?;
    // Retired identity never authorizes reading a successor State body.
    let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1 AND status='active' AND json_extract(payload_json,'$.agent_id')=agent_id AND json_extract(payload_json,'$.status')=status AND CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' AND json_extract(payload_json,'$.incarnation')>0 THEN json_extract(payload_json,'$.incarnation') END=?2)",params![scope.agent_id,scope.identity_incarnation],|row|row.get(0))?;
    ensure!(current, TaskSnapshotError::RetiredScope);
    let state_bytes: usize = tx.query_row("SELECT COALESCE((SELECT length(CAST(payload_json AS BLOB)) FROM agent_states WHERE agent_id=?1),0)",[&scope.agent_id],|row|row.get(0))?;
    material.charge_record_address(0, state_bytes)?;
    let state_nodes:usize=tx.query_row("SELECT COALESCE((SELECT COUNT(*) FROM agent_states s,json_tree(s.payload_json) WHERE s.agent_id=?1),0)",[&scope.agent_id],|row|row.get(0))?;
    material.charge_ids(0, state_nodes)?;
    let facts = scope_facts(tx, scope, false)?.ok_or(TaskSnapshotError::RetiredScope)?;
    ensure!(
        facts.state.as_deref() == Some(expected_state),
        "Task output State changed from its original publication"
    );
    let actual: Option<u64> = tx.query_row("SELECT revision FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",params![scope.agent_id,scope.identity_incarnation],|row|row.get(0)).optional()?;
    ensure!(
        actual == Some(revision),
        TaskSnapshotError::RevisionMismatch {
            expected: revision,
            actual
        }
    );
    let seed_bytes: usize = tx.query_row("SELECT COALESCE(length(CAST(mode AS BLOB)),0)+COALESCE(length(CAST(seed_id AS BLOB)),0) FROM agent_episode_continuity WHERE agent_id=?1 AND identity_incarnation=?2",params![scope.agent_id,scope.identity_incarnation],|row|row.get(0))?;
    material.charge_ids(seed_bytes, 2)?;
    let seed = binding(tx, scope)?;
    let mut read = TaskInputReadAuthorization {
        tx,
        scope,
        seed,
        material,
    };
    read.validate_target(tx, key, task)?;
    Ok(read)
}

impl TaskInputReadAuthorization<'_, '_, '_> {
    pub(super) fn validate_target(
        &mut self,
        tx: &Transaction<'_>,
        key: &TaskKey,
        task: Option<&QualifiedTaskFact>,
    ) -> Result<()> {
        self.validates_tx(tx)?;
        let scope = self.scope;
        let seed = self.seed.as_deref();
        let material = &mut self.material;
        if let Some(task) = task {
            ensure!(
                task.locator.scope == *scope && task.locator.key == *key,
                "Task/Input original locator differs"
            );
            let same_owner: Option<bool> = tx
                .query_row(
                    "SELECT owner_agent_id=?2 FROM tasks WHERE task_id=?1",
                    params![key.id, scope.agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            ensure!(
                same_owner.is_some(),
                TaskSnapshotError::CanonicalChanged(key.clone())
            );
            ensure!(
                same_owner == Some(true),
                TaskSnapshotError::ForeignRecord(key.clone())
            );
            ensure!(
                publication(tx, scope, key)?
                    .is_some_and(|p| p.availability == TaskAvailability::Present
                        && p.revision == task.locator.revision),
                TaskSnapshotError::CanonicalChanged(key.clone())
            );
            let size = checkpoint_material_size_on(tx, key)?
                .context("Task output canonical Task missing")?;
            material.charge_record(key, size)?;
            let stored = stored_on(tx, &scope.agent_id, key)?
                .context("Task output canonical Task missing")?;
            ensure!(
                stored.digest() == task.locator.content_digest
                    && stored.projection_digest == task.locator.projection_digest
                    && stored.fact == task.fact,
                TaskSnapshotError::CanonicalChanged(key.clone())
            );
            let member_revision = qualification::validate_member(tx, scope, seed, key, &stored)?;
            ensure!(
                member_revision == task.locator.revision,
                "Task output locator differs from its original qualified Task"
            );
        } else {
            // None is the explicit same-view global absence, never a pruned body.
            let canonical: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1)",
                [&key.id],
                |row| row.get(0),
            )?;
            let blocked = canonical || qualification::known_anywhere(tx, key)?;
            ensure!(!blocked, TaskSnapshotError::NeedsPreparation(key.clone()));
        }
        Ok(())
    }
}

impl TaskInputReadAuthorization<'_, '_, '_> {
    pub(in crate::runtime_db) fn validates_tx(&self, tx: &Transaction<'_>) -> Result<()> {
        ensure!(
            std::ptr::eq(tx, self.tx),
            "Task/Input read crossed its original transaction"
        );
        Ok(())
    }
    pub(in crate::runtime_db) fn scope(&self) -> &InputEvidenceScope {
        self.scope
    }
    pub(in crate::runtime_db) fn seed(&self) -> Option<&str> {
        self.seed.as_deref()
    }
    pub(in crate::runtime_db) fn charge(&mut self, bytes: usize, records: usize) -> Result<()> {
        self.material.charge_final_metadata(
            bytes
                .checked_add(
                    records
                        .checked_mul(256)
                        .context("Task/Input nodes overflow")?,
                )
                .context("Task/Input bytes overflow")?,
            records,
        )
    }
    pub(in crate::runtime_db) fn charge_body(&mut self, bytes: usize) -> Result<()> {
        self.material.charge_record_address(0, bytes)
    }
}
