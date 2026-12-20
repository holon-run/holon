use anyhow::Result;

use super::RuntimeHandle;
use crate::observability::TraceContext;
use crate::types::{
    AuthorityClass, CommandTaskSpec, ExecCommandDuplicatePolicy, TaskInputResult, TaskRecord,
};

pub struct ManagedTaskSupervisor<'a> {
    runtime: &'a RuntimeHandle,
}

impl RuntimeHandle {
    pub fn managed_tasks(&self) -> ManagedTaskSupervisor<'_> {
        ManagedTaskSupervisor { runtime: self }
    }
}

impl ManagedTaskSupervisor<'_> {
    pub(crate) async fn execute_exec_command_with_capture(
        &self,
        spec: CommandTaskSpec,
        duplicate_policy: ExecCommandDuplicatePolicy,
        authority_class: &AuthorityClass,
        trace_context: Option<&TraceContext>,
        turn_tool_call: Option<(&str, &str)>,
        attempt: Option<(
            &crate::tool::spec::ExternalCommandAttempt,
            &serde_json::Value,
        )>,
    ) -> Result<super::command_task::ExecCommandExecution> {
        self.runtime
            .execute_exec_command_with_capture(
                spec,
                duplicate_policy,
                authority_class,
                trace_context,
                turn_tool_call,
                attempt,
            )
            .await
    }

    pub(crate) async fn execute_exec_command_once_with_capture(
        &self,
        spec: CommandTaskSpec,
        authority_class: &AuthorityClass,
        context: &crate::tool::spec::ToolExecutionContext,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> Result<super::command_task::ExecCommandExecution> {
        self.runtime
            .execute_exec_command_once_with_capture(
                spec,
                authority_class,
                context,
                tool_name,
                input,
            )
            .await
    }

    pub(crate) async fn latest_task_list_entries(&self) -> Result<super::task_reads::TaskListRead> {
        self.runtime.active_task_list_snapshot(usize::MAX).await
    }

    pub async fn task_status_read(
        &self,
        task_id: &str,
    ) -> Result<super::task_reads::TaskStatusRead> {
        self.runtime.task_status_read(task_id).await
    }

    pub async fn task_output_read(
        &self,
        task_id: &str,
        block: bool,
        timeout_ms: u64,
    ) -> Result<super::tasks::TaskOutputResultRead> {
        self.runtime
            .task_output_read(task_id, block, timeout_ms)
            .await
    }

    pub async fn stop_task(
        &self,
        task_id: &str,
        authority_class: &AuthorityClass,
    ) -> Result<TaskRecord> {
        self.runtime.stop_task(task_id, authority_class).await
    }

    pub async fn task_input_with_trust(
        &self,
        task_id: &str,
        input: &str,
        authority_class: &AuthorityClass,
    ) -> Result<TaskInputResult> {
        self.runtime
            .task_input_with_trust(task_id, input, authority_class)
            .await
    }
}
