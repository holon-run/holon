//! Existing-only qualification maintenance. This ACK cannot install a Ready domain.
use super::*;

pub(super) struct ExistingTarget {
    pub(super) before: Option<StoredTask>,
    pub(super) qualified: bool,
}
/// Borrowing the original transaction prevents a proof crossing commit/rollback.
/// It carries neither a State nor permission for a new Task or Result key.
pub(crate) struct ExistingTaskMaintenanceProof<'tx, 'connection> {
    pub(super) tx: &'tx Transaction<'connection>,
    pub(super) scope: InputEvidenceScope,
    pub(super) base_revision: u64,
    pub(super) before: BTreeMap<TaskKey, ExistingTarget>,
}
impl ExistingTaskMaintenanceProof<'_, '_> {
    /// An original producer observes only an already qualified member. This
    /// getter grants neither a new key nor a business transition exception.
    pub(crate) fn qualified_task_before(&self, id: &str) -> Result<&crate::types::TaskRecord> {
        let key = TaskKey::new(TaskFamily::Task, id);
        let row = self
            .before
            .get(&key)
            .context("original Task not reserved")?;
        ensure!(row.qualified, TaskSnapshotError::NeedsPreparation(key));
        let stored = row
            .before
            .as_ref()
            .context("qualified original Task missing")?;
        let CanonicalTaskFact::Task(task) = &stored.fact else {
            anyhow::bail!("original Task family differs")
        };
        Ok(task)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskScopeInvalidation {
    pub base_revision: u64,
    pub revision: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskMaintenanceAck {
    pub scope: InputEvidenceScope,
    pub qualified_actual_keys: BTreeSet<TaskKey>,
    pub invalidation: Option<TaskScopeInvalidation>,
}

fn revision_tx(tx: &Transaction<'_>, scope: &InputEvidenceScope) -> Result<u64> {
    let row: Option<(u64,u64)> = tx.query_row(
        "SELECT revision,json_extract(coverage_json,'$.revision') FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",
        params![scope.agent_id,scope.identity_incarnation],|r|Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    match row {
        Some((normalized, payload)) => {
            ensure!(
                normalized > 0 && normalized == payload,
                "Task maintenance revision projection mismatch"
            );
            Ok(normalized)
        }
        None => Ok(1),
    }
}

/// Identity-only: NoState cleanup must not load a successor or invent empty State.
pub(super) fn require_existing_maintenance_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<()> {
    ensure!(
        !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
        "invalid Task maintenance scope"
    );
    let raw: Option<(String, String, String)> = tx
        .query_row(
            "SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",
            [&scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (agent, status, payload) = raw.context("Task maintenance identity missing")?;
    let identity = repositories::decode_agent_identity_payload(&payload)?;
    ensure!(
        agent == scope.agent_id
            && identity.agent_id == agent
            && identity.incarnation == scope.identity_incarnation
            && identity.incarnation > 0
            && serde_json::to_value(&identity.status)?.as_str() == Some(status.as_str()),
        "Task maintenance identity projection/incarnation mismatch"
    );
    ensure!(
        matches!(
            identity.status,
            AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
        ),
        "Task maintenance scope retired"
    );
    binding(tx, scope)?;
    Ok(())
}

pub(crate) fn prepare_existing_task_maintenance_tx<'tx, 'connection>(
    tx: &'tx Transaction<'connection>,
    scope: &InputEvidenceScope,
    keys: &BTreeSet<TaskKey>,
) -> Result<ExistingTaskMaintenanceProof<'tx, 'connection>> {
    require_existing_maintenance_scope_tx(tx, scope)?;
    let seed = binding(tx, scope)?;
    let mut before = BTreeMap::new();
    for key in keys {
        ensure!(!key.id.is_empty(), "empty Task maintenance target");
        ensure!(
            !is_pruned_anywhere(tx, key)?,
            "Task maintenance cannot revive pruned ID"
        );
        let qualified = publication(tx, scope, key)?
            .is_some_and(|p| p.availability == TaskAvailability::Present);
        ensure!(
            qualified
                || !canonical_address_exists(tx, key)?
                || is_raw_owned_address(tx, &scope.agent_id, key)?,
            "Task maintenance crossed generation"
        );
        let stored = stored_on(tx, &scope.agent_id, key)?;
        if qualified {
            let item = stored
                .as_ref()
                .context("qualified Task maintenance body missing")?;
            validate_member(tx, scope, seed.as_deref(), key, item)?;
        }
        before.insert(
            key.clone(),
            ExistingTarget {
                before: stored,
                qualified,
            },
        );
    }
    Ok(ExistingTaskMaintenanceProof {
        tx,
        scope: scope.clone(),
        base_revision: revision_tx(tx, scope)?,
        before,
    })
}

/// Call only with IDs acknowledged by actual writes, before the original whole
/// receipt. Raw old business cleanup is retained without granting qualification.
pub(crate) fn register_existing_task_maintenance_tx(
    tx: &Transaction<'_>,
    proof: ExistingTaskMaintenanceProof<'_, '_>,
    actual_keys: &BTreeSet<TaskKey>,
) -> Result<TaskMaintenanceAck> {
    register_with_derived_tx(tx, proof, actual_keys, &BTreeSet::new())
}
pub(super) fn register_with_derived_tx(
    tx: &Transaction<'_>,
    proof: ExistingTaskMaintenanceProof<'_, '_>,
    actual_keys: &BTreeSet<TaskKey>,
    derived: &BTreeSet<TaskKey>,
) -> Result<TaskMaintenanceAck> {
    ensure!(
        std::ptr::eq(tx, proof.tx),
        "Task maintenance proof belongs to another transaction"
    );
    require_existing_maintenance_scope_tx(tx, &proof.scope)?;
    ensure!(
        revision_tx(tx, &proof.scope)? == proof.base_revision,
        "Task maintenance base changed"
    );
    ensure!(
        actual_keys.iter().all(|key| proof.before.contains_key(key)),
        "Task maintenance actual writes exceed original footprint"
    );
    let mut ack = TaskMaintenanceAck {
        scope: proof.scope.clone(),
        qualified_actual_keys: BTreeSet::new(),
        invalidation: None,
    };
    if actual_keys.is_empty() {
        return Ok(ack);
    }
    let revision = proof
        .base_revision
        .checked_add(1)
        .context("Task maintenance revision overflow")?;
    for key in actual_keys {
        let before = &proof.before[key];
        ensure!(
            before.before.is_some() || derived.contains(key),
            "existing Task maintenance cannot create a new ID"
        );
        let after = stored_on(tx, &proof.scope.agent_id, key)?;
        ensure!(
            !derived.contains(key) || after.is_some(),
            "derived Result actual body missing"
        );
        if !before.qualified {
            continue;
        }
        if after.is_some() {
            publish_owned(tx, &proof.scope, key, revision)?;
        } else {
            publish_pruned(
                tx,
                &proof.scope,
                key,
                revision,
                before
                    .before
                    .as_ref()
                    .context("Task prune lacks an original body")?,
            )?;
        }
        ack.qualified_actual_keys.insert(key.clone());
    }
    // Task-only writes can change a Result predicate, including raw old Tasks.
    // A sparse ACK deliberately discards all completeness/negative observations.
    let mut sparse = writes::empty_coverage(revision);
    if let Some(previous) = loader::current_coverage(tx, &proof.scope)? {
        // Maintenance cannot create a Task. Keep only the existing active
        // RunOnce interval so the next ordinary preparation can reobserve it.
        sparse.query.birth_cursor = previous.query.birth_cursor;
        sparse.query.birth_after = previous.query.birth_after;
        sparse.query.born_task_seqs = previous.query.born_task_seqs;
    }
    loader::persist_coverage(tx, &proof.scope, &sparse)?;
    ack.invalidation = Some(TaskScopeInvalidation {
        base_revision: proof.base_revision,
        revision,
    });
    Ok(ack)
}
