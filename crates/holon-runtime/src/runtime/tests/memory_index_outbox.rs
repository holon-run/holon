use super::super::*;
use super::support::*;
use crate::runtime::resident_input_evidence::InputEvidenceScope;
use crate::runtime_db::{
    prepared_input_evidence::InputEvidenceWrite, transitions::InputMutationExecution,
};
use crate::types::{AuthorityClass, ToolExecutionRecord, ToolExecutionStatus};

/// Tool evidence that the runtime commits through prepared input evidence is
/// durable, but it no longer schedules memory index work.
#[tokio::test]
async fn prepared_tool_evidence_commits_without_memory_index_work() -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let scope = InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let record = ToolExecutionRecord {
        id: "tool-prepared-index".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: runtime.now(),
        completed_at: Some(runtime.now()),
        duration_ms: 1,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd": "echo prepared tool index"}),
        output: serde_json::json!({"exit_code": 0}),
        summary: "command exited".into(),
        call_binding: None,
        invocation_surface: None,
    };
    let storage = runtime.storage();
    let prepared = storage.prepare_input_evidence(
        scope,
        "prepared-tool-index-writer".into(),
        runtime.now(),
        InputEvidenceWrite::Tool(record.clone()),
    )?;
    assert!(matches!(
        storage.commit_prepared_input_evidence(&prepared)?,
        InputMutationExecution::Committed { .. }
    ));

    assert_eq!(
        storage
            .read_tool_execution_by_id(&record.id)?
            .map(|stored| stored.id),
        Some(record.id.clone())
    );
    let changes = runtime
        .runtime_db()
        .runtime_index_outbox()
        .read_after("default", 0, 10)?;
    assert!(
        changes.is_empty(),
        "prepared tool evidence must not schedule index work: {changes:?}"
    );
    Ok(())
}
