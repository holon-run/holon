use super::*;
use crate::types::{AgentLifecycleDisposition, ChildAgentWorkspaceMode};
#[tokio::test]
async fn actual_worktree_running_source_carries_qualified_birth_and_raw_work() -> Result<()> {
    let harness = crate::runtime::tests::support::LifecycleHarness::new();
    let runtime = harness.runtime();
    let work = runtime
        .create_work_item("original worktree owner".into(), None, None, vec![])
        .await?;
    let at = runtime.now();
    let task = TaskRecord {
        id: crate::ids::task_id(),
        agent_id: "default".into(),
        kind: TaskKind::WorktreeSubagentTask,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: Some(work.id.clone()),
        summary: Some("original worktree Running".into()),
        detail: Some(serde_json::json!({"workspace_mode":"worktree"})),
        recovery: Some(TaskRecoverySpec::ChildAgentTask {
            summary: "original worktree Running".into(),
            prompt: "accepted".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            workspace_mode: ChildAgentWorkspaceMode::Worktree,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    runtime
        .persist_task_transition(&task, "actual_worktree_running_admission")
        .await?;
    runtime
        .emit_worktree_child_task_running_status(
            &task.agent_id,
            &task.id,
            &AuthorityClass::OperatorInstruction,
        )
        .await?;
    let raw:String=runtime.runtime_db().connection()?.query_row("SELECT payload_json FROM messages WHERE kind='task_status' AND json_extract(payload_json,'$.metadata.task_id')=?1 ORDER BY rowid DESC LIMIT 1",[&task.id],|r|r.get(0))?;
    let message: MessageEnvelope = serde_json::from_str(&raw)?;
    assert!(message.message_seq.is_some_and(|seq| seq > 0));
    assert_eq!(message.work_item_id, task.work_item_id);
    let metadata = message.metadata.as_ref().unwrap();
    assert_eq!(
        metadata["task_created_at"],
        serde_json::to_value(task.created_at)?
    );
    assert_eq!(
        metadata["work_item_id"],
        serde_json::to_value(&task.work_item_id)?
    );
    assert_eq!(metadata["task_detail"], serde_json::to_value(&task.detail)?);
    assert_eq!(
        metadata["task_recovery"],
        serde_json::to_value(&task.recovery)?
    );
    assert_eq!(
        runtime
            .runtime_db()
            .tasks()
            .latest(&task.id)?
            .unwrap()
            .created_at,
        task.created_at
    );
    Ok(())
}
