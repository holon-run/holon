//! Original accepted Command terminal results; no new execution admission.
mod recovery;
pub(crate) use recovery::OriginalCommandTaskSparseRecovery;

use crate::runtime::{
    resident_input_evidence::InputEvidenceScope,
    resident_task::{TaskFactLocator, TaskFamily},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OriginalCommandTaskAddress {
    pub scope: InputEvidenceScope,
    pub admitted: TaskFactLocator,
    pub owner_epoch: u64,
    pub lease_id: String,
    pub generation_digest: String,
}
impl OriginalCommandTaskAddress {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.scope == self.admitted.scope
                && self.scope.identity_incarnation > 0
                && !self.scope.agent_id.is_empty()
                && self.admitted.key.family == TaskFamily::Task
                && !self.admitted.key.id.is_empty()
                && self.admitted.revision > 0
                && self.owner_epoch > 0
                && !self.lease_id.is_empty()
                && valid_digest(&self.admitted.content_digest)
                && valid_digest(&self.admitted.projection_digest)
                && valid_digest(&self.generation_digest),
            "original Command producer address invalid"
        );
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandTaskTerminalInstallMode {
    Current,
    NoState,
    Retired,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CommandTaskTerminalResult {
    Delivered {
        message_id: String,
    },
    NoOp,
    NotRequested,
    Unavailable {
        reason: CommandTaskTerminalUnavailable,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CommandTaskTerminalUnavailable {
    OwnerNoState,
    ScopeRetired,
}
/// The disposition reports this accepted producer, never a desired Task DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandTaskTerminalAck {
    pub original: OriginalCommandTaskAddress,
    pub install_mode: CommandTaskTerminalInstallMode,
    pub task_changed: bool,
    pub result: CommandTaskTerminalResult,
}
fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
impl CommandTaskTerminalAck {
    pub(crate) fn validate(
        &self,
        prepared: &super::input_mutation_receipts::PreparedInputMutation,
    ) -> Result<()> {
        self.original.validate()?;
        ensure!(
            prepared.family() == super::input_mutation_receipts::InputMutationFamily::Task
                && prepared.scopes() == std::slice::from_ref(&self.original.scope),
            "Command terminal ACK differs from original receipt group"
        );
        match (&self.install_mode, &self.result) {
            (
                CommandTaskTerminalInstallMode::Current,
                CommandTaskTerminalResult::Delivered { message_id },
            ) => ensure!(
                !message_id.is_empty(),
                "Command terminal delivery identity empty"
            ),
            (CommandTaskTerminalInstallMode::Current, CommandTaskTerminalResult::NoOp) => {
                ensure!(!self.task_changed, "Command no-op reports a Task write");
            }
            (CommandTaskTerminalInstallMode::Current, CommandTaskTerminalResult::NotRequested) => {}
            (
                CommandTaskTerminalInstallMode::NoState,
                CommandTaskTerminalResult::Unavailable {
                    reason: CommandTaskTerminalUnavailable::OwnerNoState,
                },
            ) => {}
            (
                CommandTaskTerminalInstallMode::Retired,
                CommandTaskTerminalResult::Unavailable {
                    reason: CommandTaskTerminalUnavailable::ScopeRetired,
                },
            ) => ensure!(
                !self.task_changed,
                "retired Command terminal cannot report a Task write"
            ),
            _ => anyhow::bail!("Command terminal disposition differs from installation facts"),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OriginalCommandResultAddress {
    pub message_id: String,
    pub content_digest: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OriginalCommandTaskBefore {
    pub content_digest: String,
    pub projection_digest: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OriginalCommandTaskTerminalIntent {
    pub original: OriginalCommandTaskAddress,
    pub before: Option<OriginalCommandTaskBefore>,
    pub mode: CommandTaskTerminalInstallMode,
    pub terminal_digest: String,
    pub requested: Option<OriginalCommandResultAddress>,
    pub no_op: bool,
}

pub(crate) struct CommandTaskOwnerObservation {
    pub mode: CommandTaskTerminalInstallMode,
    pub identity: Option<crate::types::AgentIdentityRecord>,
}
/// Source provenance is checked by the caller. This reads identity metadata,
/// never a successor State or a Task body, and creates no namespace or alias.
pub(crate) fn observe_original_owner_tx(
    tx: &rusqlite::Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<CommandTaskOwnerObservation> {
    use rusqlite::OptionalExtension;
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",
            [&scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let identity = match row {
        None => None,
        Some((id, status, raw)) => {
            let identity = super::repositories::decode_agent_identity_payload(&raw)?;
            let incarnation:Option<u64>=tx.query_row("SELECT CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' AND json_extract(payload_json,'$.incarnation')>0 THEN json_extract(payload_json,'$.incarnation') END FROM agent_identities WHERE agent_id=?1",[&scope.agent_id],|r|r.get(0))?;
            ensure!(
                id == scope.agent_id
                    && identity.agent_id == id
                    && incarnation == Some(identity.incarnation)
                    && serde_json::to_value(identity.status)?.as_str() == Some(status.as_str()),
                "Command owner identity normalized projection differs"
            );
            Some(identity)
        }
    };
    let current = identity.as_ref().is_some_and(|identity| {
        identity.incarnation == scope.identity_incarnation
            && matches!(
                identity.status,
                crate::types::AgentRegistryStatus::Active
                    | crate::types::AgentRegistryStatus::Deleting
            )
    });
    let mode = if !current {
        CommandTaskTerminalInstallMode::Retired
    } else {
        // Presence is observed only after proving the original incarnation.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1)",
            [&scope.agent_id],
            |r| r.get(0),
        )?;
        if exists {
            CommandTaskTerminalInstallMode::Current
        } else {
            CommandTaskTerminalInstallMode::NoState
        }
    };
    Ok(CommandTaskOwnerObservation { mode, identity })
}

pub(crate) fn read_original_state_tx(
    tx: &rusqlite::Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<crate::types::AgentState> {
    let (agent, run, payload): (String, Option<String>, String) = tx.query_row(
        "SELECT agent_id,current_run_id,payload_json FROM agent_states WHERE agent_id=?1",
        [&scope.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let pending = super::current_query::pending_queue_count(tx, &scope.agent_id)?;
    let state = super::repositories::decode_agent_state_projection(&payload, pending)?;
    ensure!(
        agent == scope.agent_id && state.id == agent && state.current_run_id == run,
        "Command State normalized projection differs"
    );
    Ok(state)
}
pub(crate) fn merge_original_cancel_flags(
    incoming: &mut crate::types::TaskRecord,
    before: &crate::types::TaskRecord,
) -> Result<()> {
    use anyhow::Context;
    let cancelled = incoming.status == crate::types::TaskStatus::Cancelled;
    let incoming = incoming
        .detail
        .as_mut()
        .and_then(|detail| detail.as_object_mut())
        .context("Command terminal detail is not an object")?;
    for field in ["cancel_requested", "force_stop_requested"] {
        let frozen = incoming
            .get(field)
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let actual = before
            .detail
            .as_ref()
            .and_then(|detail| detail.get(field))
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if frozen || actual {
            incoming.insert(field.into(), serde_json::json!(true));
        }
    }
    if cancelled {
        // A Force accepted after the terminal body was frozen still wins in
        // the current Task, without replacing the original result message.
        let reason = if incoming
            .get("force_stop_requested")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            Some("force_stop_requested")
        } else if incoming
            .get("cancel_requested")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            Some("cancel_requested")
        } else {
            None
        };
        if let Some(reason) = reason {
            incoming.insert("cancelled_reason".into(), serde_json::json!(reason));
        }
    }
    Ok(())
}

pub(crate) struct OriginalCommandTaskInputView<'tx, 'connection, 'command> {
    tx: &'tx rusqlite::Transaction<'connection>,
    scope: &'command InputEvidenceScope,
    task: &'command crate::types::TaskRecord,
    message: &'command crate::types::MessageEnvelope,
}
impl<'tx, 'connection, 'command> OriginalCommandTaskInputView<'tx, 'connection, 'command> {
    pub(crate) fn prepare_tx(
        tx: &'tx rusqlite::Transaction<'connection>,
        source: &crate::runtime::OriginalCommandTaskProducer,
        proof: &super::task_snapshot::TaskWriteProof,
        task: &'command crate::types::TaskRecord,
        message: &'command crate::types::MessageEnvelope,
        intent: &'command OriginalCommandTaskTerminalIntent,
    ) -> Result<Self> {
        use anyhow::Context;
        let before = intent
            .before
            .as_ref()
            .context("Command derived Message lacks original before-version")?;
        proof.validate_task_before_tx(tx, &task.id)?;
        proof.validate_original_producer_before(
            &intent.original.scope,
            &task.id,
            &before.content_digest,
            &before.projection_digest,
        )?;
        let view = source.source_view()?;
        ensure!(
            view.address() == &intent.original && proof.scope() == &intent.original.scope,
            "Command derived Message source differs"
        );
        view.validate_original_generation(proof.task_before(&task.id)?)?;
        view.validate_terminal_generation(task, Some(message))?;
        source.validate_terminal_message(task, message, &intent.terminal_digest)?;
        ensure!(
            super::TaskResultSettlementRecord::pending(task, message, message.created_at)?
                .is_none(),
            "Command no-rejoin bridge cannot substitute a Result obligation"
        );
        ensure!(
            message.agent_id == intent.original.scope.agent_id
                && message.task_id.as_deref() == Some(task.id.as_str())
                && matches!(&message.origin,crate::types::MessageOrigin::Task{task_id} if task_id==&task.id)
                && message.kind == crate::types::MessageKind::TaskResult
                && message.authority_class == crate::types::AuthorityClass::RuntimeInstruction
                && message.delivery_surface
                    == Some(crate::types::MessageDeliverySurface::TaskRejoin)
                && message.admission_context == Some(crate::types::AdmissionContext::RuntimeOwned),
            "Command derived Message provenance differs"
        );
        Ok(Self {
            tx,
            scope: &intent.original.scope,
            task,
            message,
        })
    }
    /// Same D3 derived-input bridge for the other closed accepted producer.
    /// A child-id/Task DTO cannot manufacture this source capability.
    pub(in crate::runtime_db) fn prepare_child_tx(
        tx: &'tx rusqlite::Transaction<'connection>,
        source: &crate::runtime::OriginalChildTaskProducer,
        proof: &super::task_snapshot::TaskWriteProof,
        task: &'command crate::types::TaskRecord,
        message: &'command crate::types::MessageEnvelope,
        scope: &'command InputEvidenceScope,
        before: &OriginalCommandTaskBefore,
        terminal_digest: &str,
        requested_digest: &str,
    ) -> Result<Self> {
        proof.validate_task_before_tx(tx, &task.id)?;
        proof.validate_original_producer_before(
            scope,
            &task.id,
            &before.content_digest,
            &before.projection_digest,
        )?;
        let view = source.source_view()?;
        ensure!(
            &view.address().scope == scope && proof.scope() == scope,
            "child derived input crossed original scope"
        );
        view.validate_generation(proof.task_before(&task.id)?)?;
        view.validate_generation(task)?;
        source.validate_terminal_message(task, message, terminal_digest)?;
        ensure!(
            super::input_mutation_receipts::canonical_command_digest(message)? == requested_digest,
            "child derived Message differs from its frozen enclosing command"
        );
        ensure!(
            super::TaskResultSettlementRecord::pending(task, message, message.created_at)?
                .is_none(),
            "child no-rejoin bridge cannot substitute a Result obligation"
        );
        ensure!(
            message.agent_id == scope.agent_id
                && message.task_id.as_deref() == Some(task.id.as_str())
                && matches!(&message.origin,crate::types::MessageOrigin::Task{task_id} if task_id==&task.id)
                && message.kind == crate::types::MessageKind::TaskResult
                && message.authority_class == crate::types::AuthorityClass::RuntimeInstruction
                && message.delivery_surface
                    == Some(crate::types::MessageDeliverySurface::TaskRejoin)
                && message.admission_context == Some(crate::types::AdmissionContext::RuntimeOwned),
            "child derived Message provenance differs"
        );
        Ok(Self {
            tx,
            scope,
            task,
            message,
        })
    }
    pub(crate) fn validate_tx(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        ensure!(
            std::ptr::eq(tx, self.tx),
            "Command derived Message belongs to another transaction"
        );
        Ok(())
    }
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        self.scope
    }
    pub(crate) fn task(&self) -> &crate::types::TaskRecord {
        self.task
    }
    pub(crate) fn message(&self) -> &crate::types::MessageEnvelope {
        self.message
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod cancel_flag_tests {
    use super::*;
    use crate::types::{TaskKind, TaskRecord, TaskStatus};

    #[test]
    fn command_cancel_flag_merge_keeps_absent_false_shape_and_monotone_true() -> Result<()> {
        let at = "2026-10-01T00:00:00Z".parse()?;
        for field in ["cancel_requested", "force_stop_requested"] {
            for previous in [None, Some(false), Some(true)] {
                for frozen in [None, Some(false), Some(true)] {
                    let mut before = TaskRecord {
                        id: "original-command".into(),
                        agent_id: "original-owner".into(),
                        kind: TaskKind::CommandTask,
                        status: TaskStatus::Cancelling,
                        created_at: at,
                        updated_at: at,
                        parent_message_id: None,
                        work_item_id: None,
                        summary: None,
                        detail: Some(serde_json::json!({"kept":"original"})),
                        recovery: None,
                    };
                    if let Some(value) = previous {
                        before.detail.as_mut().unwrap()[field] = serde_json::json!(value);
                    }
                    let mut incoming = before.clone();
                    incoming.status = TaskStatus::Cancelled;
                    incoming.detail = Some(serde_json::json!({"kept":"terminal"}));
                    if let Some(value) = frozen {
                        incoming.detail.as_mut().unwrap()[field] = serde_json::json!(value);
                    }
                    merge_original_cancel_flags(&mut incoming, &before)?;
                    let expected = if previous == Some(true) || frozen == Some(true) {
                        Some(serde_json::json!(true))
                    } else {
                        frozen.map(|value| serde_json::json!(value))
                    };
                    assert_eq!(
                        incoming.detail.as_ref().unwrap().get(field),
                        expected.as_ref(),
                        "{field} previous={previous:?} frozen={frozen:?}"
                    );
                    assert_eq!(incoming.detail.as_ref().unwrap()["kept"], "terminal");
                    let other = if field == "cancel_requested" {
                        "force_stop_requested"
                    } else {
                        "cancel_requested"
                    };
                    assert!(incoming.detail.as_ref().unwrap().get(other).is_none());
                    let reason = expected
                        .as_ref()
                        .filter(|value| value.as_bool() == Some(true))
                        .map(|_| {
                            if field == "force_stop_requested" {
                                "force_stop_requested"
                            } else {
                                "cancel_requested"
                            }
                        });
                    assert_eq!(
                        incoming
                            .detail
                            .as_ref()
                            .unwrap()
                            .get("cancelled_reason")
                            .and_then(serde_json::Value::as_str),
                        reason
                    );
                }
            }
        }
        Ok(())
    }
}
