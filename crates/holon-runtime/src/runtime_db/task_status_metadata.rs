//! Original Control completion metadata, separate from physical cleanup authority.
mod recovery;
pub(crate) use recovery::{TaskStatusMetadataReadView, TaskStatusMetadataSparseRecovery};

use crate::{
    runtime::{
        resident_input_evidence::InputEvidenceScope,
        resident_task::{QualifiedTaskFact, TaskFamily},
    },
    runtime_db::{
        control_transition::{ControlCancellationKind, ControlCancellationTarget, ControlKey},
        input_mutation_receipts::{InputMutationFamily, PreparedInputMutation},
    },
};
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatusMetadataInstallMode {
    Current,
    NoState,
    Retired,
}
impl From<super::command_task_terminal::CommandTaskTerminalInstallMode>
    for TaskStatusMetadataInstallMode
{
    fn from(value: super::command_task_terminal::CommandTaskTerminalInstallMode) -> Self {
        use super::command_task_terminal::CommandTaskTerminalInstallMode as Mode;
        match value {
            Mode::Current => Self::Current,
            Mode::NoState => Self::NoState,
            Mode::Retired => Self::Retired,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskStatusMetadataAck {
    pub key: ControlKey,
    pub obligation_id: String,
    pub target_digest: String,
    pub source_changed: bool,
    pub install_mode: TaskStatusMetadataInstallMode,
    pub task_revision: Option<u64>,
}
impl TaskStatusMetadataAck {
    pub(crate) fn validate(&self, prepared: &PreparedInputMutation) -> Result<()> {
        ensure!(
            prepared.family() == InputMutationFamily::Task
                && prepared.scopes().len() == 1
                && prepared.scopes()[0].agent_id == self.key.agent_id
                && prepared.scopes()[0].identity_incarnation == self.key.identity_incarnation
                && !self.key.command_id.is_empty()
                && !self.obligation_id.is_empty()
                && self.target_digest.len() == 64
                && self.target_digest.bytes().all(|b| b.is_ascii_hexdigit())
                && self.task_revision.is_none_or(|revision| revision > 0)
                && (self.install_mode == TaskStatusMetadataInstallMode::Current
                    || self.task_revision.is_none()),
            "TaskStatus metadata ACK differs from its original scope"
        );
        Ok(())
    }
}

/// This is a materialization selection, not source or business write authority.
#[derive(Debug)]
pub(crate) struct TaskStatusMetadataSelection {
    pub(in crate::runtime_db) revision: u64,
    pub(in crate::runtime_db) records: Vec<Arc<QualifiedTaskFact>>,
}
impl TaskStatusMetadataSelection {
    pub(crate) fn single(
        scope: &InputEvidenceScope,
        revision: u64,
        record: &Arc<QualifiedTaskFact>,
    ) -> Result<Self> {
        ensure!(
            revision > 0
                && &record.locator.scope == scope
                && record.locator.key.family == TaskFamily::Task,
            "TaskStatus metadata selection crossed scope/family"
        );
        Ok(Self {
            revision,
            records: vec![record.clone()],
        })
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct FrozenControlWorktreeCompletion {
    pub(in crate::runtime_db) scope: InputEvidenceScope,
    pub(in crate::runtime_db) key: ControlKey,
    pub(in crate::runtime_db) target: ControlCancellationTarget,
    pub(in crate::runtime_db) evidence: Value,
    pub(in crate::runtime_db) at: DateTime<Utc>,
    pub(in crate::runtime_db) audits: Vec<crate::types::AuditEvent>,
    pub(in crate::runtime_db) completed: bool,
}
impl FrozenControlWorktreeCompletion {
    #[cfg(test)]
    pub(crate) fn freeze(
        key: &ControlKey,
        target: &ControlCancellationTarget,
        evidence: &Value,
        at: DateTime<Utc>,
    ) -> Result<Self> {
        Self::freeze_with_audits(key, target, evidence, &[], true, at)
    }
    pub(crate) fn freeze_with_audits(
        key: &ControlKey,
        target: &ControlCancellationTarget,
        evidence: &Value,
        audits: &[crate::types::AuditEvent],
        completed: bool,
        at: DateTime<Utc>,
    ) -> Result<Self> {
        ensure!(
            key.identity_incarnation > 0
                && !key.agent_id.is_empty()
                && !key.command_id.is_empty()
                && target.target_kind == ControlCancellationKind::Worktree
                && !target.obligation_id.is_empty()
                && !target.target_identity.is_empty()
                && !evidence.is_null(),
            "invalid original Control worktree completion"
        );
        let scope = InputEvidenceScope {
            agent_id: key.agent_id.clone(),
            identity_incarnation: key.identity_incarnation,
        };
        Ok(Self {
            scope,
            key: key.clone(),
            target: target.clone(),
            evidence: evidence.clone(),
            at,
            audits: audits.to_vec(),
            completed,
        })
    }
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }
    pub(crate) fn task_id(&self) -> &str {
        &self.target.target_identity
    }
}

/// Exact original target state, without decoding a current obligation pool.
pub(crate) fn original_target_completed_tx(
    tx: &Transaction<'_>,
    key: &ControlKey,
    target: &ControlCancellationTarget,
) -> Result<bool> {
    let encoded = serde_json::to_string(target)?;
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM control_cancellation_obligations WHERE agent_id=?1 AND identity_incarnation=?2 AND command_id=?3 AND obligation_id=?4 AND state='completed' AND target_json=?5)",params![key.agent_id,key.identity_incarnation,key.command_id,target.obligation_id,encoded],|r|r.get(0))?)
}
