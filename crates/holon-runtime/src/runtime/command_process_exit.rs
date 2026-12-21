//! Only the original Command runner's successful wait/status path constructs this.
use super::super::control_cancellation::ControlJoinLease;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    system::{
        process::{RegisteredProcessGroupProbe, RegisteredProcessGroupQuiescence},
        RunningProcess, RunningProcessExitStatus,
    },
    types::TaskRecord,
};
use anyhow::{ensure, Result};
use std::sync::Arc;

pub(in crate::runtime) struct OriginalCommandProcessExit {
    scope: InputEvidenceScope,
    lease_id: String,
    task_id: String,
    generation: serde_json::Value,
    code: Option<i32>,
    signal: Option<String>,
    group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
}
impl OriginalCommandProcessExit {
    // Visibility is only the Command runner module, not arbitrary runtime callers.
    pub(super) fn from_successful_process_exit(
        scope: &InputEvidenceScope,
        task: &TaskRecord,
        lease: &ControlJoinLease,
        status: &RunningProcessExitStatus,
        process: &dyn RunningProcess,
    ) -> Result<Arc<Self>> {
        ensure!(
            task.kind == crate::types::TaskKind::CommandTask
                && task.agent_id == scope.agent_id
                && lease.is_command_producer()
                && lease.target_id() == task.id,
            "original Command process exit differs from registered lease"
        );
        ensure!(
            lease.matches_task_generation(task),
            "original Command process exit changed generation"
        );
        Ok(Arc::new(Self {
            scope: scope.clone(),
            lease_id: lease.lease_id().to_owned(),
            task_id: task.id.clone(),
            generation: lease.domain_generation().clone(),
            code: status.code(),
            signal: status.signal().map(str::to_owned),
            group: process.registered_group_probe(),
        }))
    }
    pub(in crate::runtime) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }
    pub(in crate::runtime) fn matches_lease(&self, lease: &ControlJoinLease) -> bool {
        self.lease_id == lease.lease_id()
            && self.task_id == lease.target_id()
            && &self.generation == lease.domain_generation()
    }
    pub(in crate::runtime) fn same_exit(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.lease_id == other.lease_id
            && self.task_id == other.task_id
            && self.generation == other.generation
            && self.code == other.code
            && self.signal == other.signal
    }
    pub(in crate::runtime) fn group_is_empty(&self) -> bool {
        self.group
            .as_ref()
            .is_some_and(|p| p.observe() == RegisteredProcessGroupQuiescence::Empty)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(all(test, unix))]
#[path = "command_process_exit/tests.rs"]
mod tests;
