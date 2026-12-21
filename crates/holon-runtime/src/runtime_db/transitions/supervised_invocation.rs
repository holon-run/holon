use anyhow::{ensure, Context, Result};
use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;

use super::{QueueMutation, QueueOperation, QueueTransitionCommand};
use crate::{
    domain::agent::{AgentCanonicalDurability, AgentLifecycleAttachment, AgentSupervisionState},
    runtime_db::{
        agent_relations::canonical_relations_from_connection,
        repositories::{decode_agent_identity_payload, decode_task_payload, is_active_task_status},
    },
    types::{
        AdmissionContext, AgentKind, AgentOwnership, AgentRegistryStatus, AgentVisibility,
        MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, QueueEntryStatus,
        TaskKind, TaskRecord,
    },
};

// Cross-agent source binding must share the child message admission transaction.
pub(super) fn prepare_admission_tx(
    tx: &Transaction<'_>,
    command: &QueueTransitionCommand,
    expected: &TaskRecord,
    incarnation: u64,
) -> Result<Option<TaskRecord>> {
    let [message] = command.message_evidence.as_slice() else {
        anyhow::bail!("supervised_invocation_requires_one_message");
    };
    let QueueMutation::Upsert(queue) = &command.mutation else {
        anyhow::bail!("supervised_invocation_requires_queue_admission");
    };
    ensure!(
        command.operation == QueueOperation::Admit
            && queue.status == QueueEntryStatus::Queued
            && queue.agent_id == command.agent_id
            && message.agent_id == command.agent_id
            && queue.message_id == message.id
            && !message.id.trim().is_empty(),
        "supervised_invocation_invalid_admission"
    );
    let payload: String = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id = ?1",
            [&expected.id],
            |row| row.get(0),
        )
        .optional()?
        .context("supervised_invocation_missing_parent_task")?;
    let current = decode_task_payload(&payload)?;
    ensure!(
        current.agent_id == expected.agent_id,
        "supervised_invocation_task_owner_mismatch"
    );
    ensure!(
        is_active_task_status(&current.status)
            && is_active_task_status(&expected.status)
            && (current.kind.is_child_agent() || current.kind == TaskKind::ActorInvocation),
        "supervised_invocation_parent_task_not_active_child"
    );
    let payload: String = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
            [&message.agent_id],
            |row| row.get(0),
        )
        .optional()?
        .context("supervised_invocation_missing_child")?;
    let child = decode_agent_identity_payload(&payload)?;
    ensure!(
        child.status == AgentRegistryStatus::Active
            && child.deleted_at.is_none()
            && child.kind == AgentKind::Child
            && child.ownership() == AgentOwnership::ParentSupervised
            && child.agent_id != current.agent_id
            && child.incarnation == incarnation
            && child.parent_agent_id.as_deref() == Some(current.agent_id.as_str())
            && child.delegated_from_task_id.as_deref() == Some(current.id.as_str()),
        "supervised_invocation_child_identity_mismatch"
    );
    let relations = canonical_relations_from_connection(tx, &child.agent_id)?
        .context("supervised_invocation_missing_child_relations")?;
    // The initial task has no child target yet, so its legacy projection can
    // disagree until this transaction writes the binding. Check the actual axes.
    ensure!(
        relations.supervision.as_ref().is_some_and(|supervision| {
            supervision.supervisor_agent_id == current.agent_id
                && supervision.child_agent_id == child.agent_id
                && supervision.delegated_from_task_id.as_deref() == Some(current.id.as_str())
                && supervision.state == AgentSupervisionState::Active
        }) && relations.durability.as_ref().is_some_and(|durability| {
            durability.durability == AgentCanonicalDurability::Ephemeral
        }) && relations
            .lifecycle_attachment
            .as_ref()
            .is_some_and(|attachment| {
                attachment.attachment == AgentLifecycleAttachment::SupervisionAttached
            }),
        "supervised_invocation_child_supervision_mismatch"
    );
    let metadata = message
        .metadata
        .as_ref()
        .context("supervised_invocation_missing_metadata")?;
    ensure!(
        matches!(&message.origin, MessageOrigin::Task { task_id } if task_id == &current.id)
            && message.task_id.as_deref() == Some(current.id.as_str())
            && message.kind == MessageKind::InternalFollowup
            && message.delivery_surface == Some(MessageDeliverySurface::RuntimeSystem)
            && message.admission_context == Some(AdmissionContext::RuntimeOwned)
            && metadata.get("parent_agent_id").and_then(|v| v.as_str())
                == Some(current.agent_id.as_str())
            && metadata.get("child_agent_id").and_then(|v| v.as_str())
                == Some(child.agent_id.as_str())
            && metadata.get("delegated_task_id").and_then(|v| v.as_str())
                == Some(current.id.as_str())
            && metadata.get("supervision_task_id").and_then(|v| v.as_str())
                == Some(current.id.as_str())
            && metadata.get("parent_supervised").and_then(|v| v.as_bool()) == Some(true),
        "supervised_invocation_source_metadata_mismatch"
    );
    let mut bound = bind_source(expected, message, incarnation)?;
    let existing_source = current
        .detail
        .as_ref()
        .and_then(|v| v.get("source_message_id"));
    if let Some(existing_source) = existing_source {
        ensure!(
            existing_source.as_str() == Some(message.id.as_str()),
            "supervised_invocation_source_binding_conflict"
        );
        bound.updated_at = current.updated_at;
        ensure!(
            bound == current,
            "supervised_invocation_parent_task_changed"
        );
        let payload: String = tx
            .query_row(
                "SELECT payload_json FROM messages WHERE message_id = ?1 AND agent_id = ?2",
                rusqlite::params![message.id, message.agent_id],
                |row| row.get(0),
            )
            .optional()?
            .context("supervised_invocation_bound_message_missing")?;
        let persisted: MessageEnvelope = serde_json::from_str(&payload)?;
        let mut replay = message.clone();
        if replay.message_seq.is_none() {
            replay.message_seq = persisted.message_seq;
        }
        ensure!(
            persisted == replay,
            "supervised_invocation_message_conflict"
        );
        let queued: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1 AND agent_id = ?2)",
            rusqlite::params![message.id, message.agent_id],
            |row| row.get(0),
        )?;
        ensure!(queued, "supervised_invocation_bound_queue_missing");
        return Ok(None);
    }
    ensure!(
        current == *expected,
        "supervised_invocation_parent_task_changed"
    );
    let admitted: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE message_id = ?1)
             OR EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1)",
        [&message.id],
        |row| row.get(0),
    )?;
    ensure!(!admitted, "supervised_invocation_source_already_admitted");
    bound.updated_at = std::cmp::max(bound.updated_at, queue.updated_at);
    Ok(Some(bound))
}

fn bind_source(
    expected: &TaskRecord,
    message: &MessageEnvelope,
    incarnation: u64,
) -> Result<TaskRecord> {
    let mut bound = expected.clone();
    let detail = bound.detail.get_or_insert_with(|| json!({}));
    let detail = detail
        .as_object_mut()
        .context("supervised_invocation_invalid_task_detail")?;
    for (key, value) in [
        ("source_message_id", json!(message.id)),
        ("source_turn_id", json!(message.turn_id)),
        ("child_agent_id", json!(message.agent_id)),
        (
            "target",
            json!({
                "kind": "child_agent",
                "agent_id": message.agent_id,
                "incarnation": incarnation,
            }),
        ),
    ] {
        if let Some(existing) = detail.get(key) {
            ensure!(
                existing == &value,
                "supervised_invocation_source_binding_conflict: {key}"
            );
        }
        detail.insert(key.into(), value);
    }
    Ok(bound)
}

#[cfg(holon_lib_test_shard = "e")]
#[cfg(test)]
mod tests;
