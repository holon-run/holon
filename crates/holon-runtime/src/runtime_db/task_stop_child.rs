//! Original child association checks; a Task id never selects a successor identity.
use super::*;
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentRegistryStatus, AgentSupervisionState,
    AgentVisibility,
};

pub(crate) struct PreparedTaskStopChildIdentity {
    pub identity: AgentIdentityRecord,
    original_teardown_revision: Option<u64>,
    _original: PreparedTaskStops,
}

impl PreparedTaskStopChildIdentity {
    /// A deleted identity readback alone never proves who deleted it.
    pub(crate) fn proves_original_teardown(
        &self,
        original: &TaskStopRecord,
        identity_revision: u64,
    ) -> bool {
        self.original_teardown_revision == Some(identity_revision)
            && self.identity.revision == identity_revision
            && self.identity.status == AgentRegistryStatus::Deleted
            && self._original.records.first().is_some_and(|record| {
                record.prepared == original.prepared
                    && record.receipt_binding() == original.receipt_binding()
                    && record.intent.child == original.intent.child
            })
            && original.intent.child.as_ref().is_some_and(|child| {
                self.identity.agent_id == child.scope.agent_id
                    && self.identity.incarnation == child.scope.identity_incarnation
            })
    }
}

pub(crate) fn prepare_task_stop_child_identity_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
    require_deleted: bool,
) -> Result<PreparedTaskStopChildIdentity> {
    let observed =
        load_task_stop_by_sequence_tx(tx, &original.intent.task.scope, original.effect_seq)?;
    let actual = observed
        .records
        .first()
        .context("TaskStop original child intent missing")?;
    ensure!(
        actual.prepared == original.prepared
            && actual.intent == original.intent
            && actual.intent_digest == original.intent_digest
            && actual.ack_task_digest == original.ack_task_digest,
        "TaskStop original child intent changed"
    );
    ensure!(
        matches!(
            actual.progress.child,
            TaskStopChildState::Pending | TaskStopChildState::RetiredJoined
        ),
        "TaskStop has no original child retirement responsibility"
    );
    validate_current_parent_generation_tx(tx, actual)?;
    let target = actual
        .intent
        .child
        .as_ref()
        .context("TaskStop original child identity unavailable")?;
    let identity = read_original_child_identity_tx(tx, target, require_deleted)?;
    let supervision_matches: bool = tx.query_row(
        "SELECT COALESCE((SELECT supervisor_agent_id=?2 AND delegated_from_task_id=?3 AND (state IN ('active','cleanup_required') OR (?4 AND state='closed')) FROM agent_supervisions WHERE child_agent_id=?1 ORDER BY revision DESC,updated_at DESC,supervision_id DESC LIMIT 1),1)",
        params![target.scope.agent_id,target.parent_agent_id,target.creation_task_id,identity.status == AgentRegistryStatus::Deleted], |row|row.get(0))?;
    ensure!(
        supervision_matches,
        "TaskStop original child supervision changed or was revoked"
    );
    Ok(PreparedTaskStopChildIdentity {
        identity,
        original_teardown_revision: None,
        _original: observed,
    })
}

/// This identity-only gate precedes parent Task body acquisition, including when
/// the parent is retired. It never reads a successor's State.
fn validate_current_parent_generation_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
) -> Result<()> {
    let scope = &original.intent.task.scope;
    let same_incarnation: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id=?1 AND json_extract(payload_json,'$.agent_id')=?1 AND COALESCE(json_extract(payload_json,'$.incarnation'),1)=?2)",
        params![scope.agent_id,scope.identity_incarnation],|row|row.get(0))?;
    ensure!(
        same_incarnation,
        "TaskStop parent identity generation changed"
    );
    ensure!(
        crate::runtime_db::task_snapshot::publication(tx, scope, &original.intent.task.key)?
            .is_some_and(super::is_present_task),
        "TaskStop current parent Task is not qualified in the original generation"
    );
    let actual = crate::runtime_db::task_snapshot::prepare_task_sql_readback_tx(
        tx,
        scope,
        &original.intent.task.key.id,
    )?;
    original.intent.validate_original(&actual.task)
}

fn read_original_child_identity_tx(
    tx: &Transaction<'_>,
    target: &TaskStopChildTarget,
    require_deleted: bool,
) -> Result<AgentIdentityRecord> {
    const PROJECTION: &str = "json_array(agent_id,kind,visibility,ownership,profile_preset,status,parent_agent_id,lineage_parent_agent_id,delegated_from_task_id,created_at,updated_at,archived_at)";
    let (payload, projection): (String, String) = tx
        .query_row(
            &format!("SELECT payload_json,{PROJECTION} FROM agent_identities WHERE agent_id=?1"),
            [&target.scope.agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .context("TaskStop original child identity is absent")?;
    let identity = crate::runtime_db::repositories::decode_agent_identity_payload(&payload)?;
    let expected = serde_json::json!([
        identity.agent_id,
        identity.kind,
        identity.visibility,
        identity.ownership,
        identity.profile_preset,
        identity.status,
        identity.parent_agent_id,
        identity.lineage_parent_agent_id,
        identity.delegated_from_task_id,
        crate::runtime_db::migrations::timestamp(identity.created_at),
        crate::runtime_db::migrations::timestamp(identity.updated_at),
        identity
            .deleted_at
            .map(crate::runtime_db::migrations::timestamp)
    ]);
    ensure!(
        serde_json::from_str::<serde_json::Value>(&projection)? == expected,
        "TaskStop child normalized identity differs from payload"
    );
    ensure!(
        identity.agent_id == target.scope.agent_id
            && identity.incarnation == target.scope.identity_incarnation
            && identity.kind == AgentKind::Child
            && identity.visibility == AgentVisibility::Private
            && identity.ownership == Some(AgentOwnership::ParentSupervised)
            && identity.parent_agent_id.as_deref() == Some(target.parent_agent_id.as_str())
            && identity.delegated_from_task_id.as_deref() == Some(target.creation_task_id.as_str()),
        "TaskStop child is not the original identity/parent/creation Task"
    );
    ensure!(
        !require_deleted || identity.status == AgentRegistryStatus::Deleted,
        "TaskStop original child was not retired before cleanup"
    );
    Ok(identity)
}

/// Recheck the original receipt and identity in the actual tombstone transaction.
pub(crate) fn tombstone_task_stop_child_tx(
    tx: &Transaction<'_>,
    original: &TaskStopRecord,
) -> Result<PreparedTaskStopChildIdentity> {
    let mut evidence = prepare_task_stop_child_identity_tx(tx, original, false)?;
    let identity = &mut evidence.identity;
    let original_teardown = identity.status == AgentRegistryStatus::Active;
    if identity.status != AgentRegistryStatus::Deleted {
        let now = std::cmp::max(
            Utc::now(),
            identity.updated_at + chrono::Duration::nanoseconds(1),
        );
        identity.status = AgentRegistryStatus::Deleted;
        identity.deleted_at = Some(now);
        identity.updated_at = now;
        identity.revision = identity
            .revision
            .checked_add(1)
            .context("TaskStop child identity revision overflow")?;
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, identity)?;
        if original_teardown {
            evidence.original_teardown_revision = Some(identity.revision);
        }
    }
    crate::runtime_db::agent_relations::transition_supervision_state_tx(
        tx,
        &identity.agent_id,
        AgentSupervisionState::Closed,
        identity.revision,
        identity.updated_at,
    )?;
    Ok(evidence)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "task_stop/child_tests.rs"]
mod tests;
