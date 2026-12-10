mod execution_protocol;
mod queue;
mod startup_claims;
mod startup_replay;
mod task;
mod wait;
mod work_item;

use super::*;
use crate::{
    domain::execution_protocol::{
        AdmitExecution, AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
        ExecutionOrigin, ExecutionOutcome, ExecutionOutcomeRecord, ExecutionPriority,
        ExecutionProtocolCommand, ExecutionProtocolState, ExecutionProvenance, ExecutionSource,
        ExecutionSourceIdentity, ExecutionTrust, SettleExecution, WaitReference,
        WorkItemExecutionRecord, WorkItemExecutionState, WorkItemOutcome,
    },
    runtime_db::{repositories::AgentDeletionAdmission, RuntimeIndexChange, RuntimeIndexOperation},
    types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        AuthorityClass, BriefKind, CompletionReportRequirement, CompletionReportState, Priority,
        QueueEntryStatus, TaskKind, TaskStatus, ToolExecutionStatus, WaitConditionKind,
        WaitConditionStatus, WakeSource, WorkItemCompletionIntent, WorkItemContinuationState,
        WorkItemState,
    },
};
use chrono::Utc;
use tempfile::TempDir;

fn runtime_db() -> Result<(TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    Ok((dir, db))
}

fn active_turn(
    agent_id: &str,
    turn_id: &str,
    turn_index: u64,
    message_id: Option<&str>,
    created_at: chrono::DateTime<Utc>,
) -> TurnRecord {
    let mut turn = TurnRecord::new(agent_id, turn_id, turn_index);
    turn.created_at = created_at;
    turn.trigger = message_id.map(|message_id| crate::types::TurnTriggerSummary {
        message_id: Some(message_id.to_string()),
        kind: crate::types::MessageKind::OperatorPrompt,
        origin: crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        authority_class: AuthorityClass::OperatorInstruction,
        priority: Priority::Normal,
        trigger_kind: None,
        task_id: None,
    });
    turn
}

fn active_agent(agent_id: &str) -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}

fn index_change(kind: &str, id: &str) -> RuntimeIndexChange {
    RuntimeIndexChange {
        agent_id: "agent-a".into(),
        source_kind: kind.into(),
        source_id: id.into(),
        source_ref: format!("{kind}:{id}"),
        operation: RuntimeIndexOperation::Upsert,
        source_updated_at: Some(Utc::now()),
        reason: "transition_test".into(),
    }
}

fn work_item(id: &str) -> WorkItemRecord {
    let mut record = WorkItemRecord::new("agent-a", "transition test", WorkItemState::Open);
    record.id = id.into();
    record
}

fn wait_condition(id: &str, work_item_id: &str, task_id: &str) -> WaitConditionRecord {
    let now = Utc::now();
    WaitConditionRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        work_item_id: Some(work_item_id.into()),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Task,
        source: Some("test".into()),
        subject_ref: Some(task_id.into()),
        waiting_for: "waiting for task".into(),
        wake_sources: vec![WakeSource::TaskResult {
            task_id: task_id.into(),
        }],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    }
}

fn deferred_completion_tool(
    turn_id: &str,
    created_at: chrono::DateTime<Utc>,
) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: "tool-deferred-completion".into(),
        agent_id: "agent-a".into(),
        work_item_id: Some("work-a".into()),
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: crate::tool::names::COMPLETE_WORK_ITEM.into(),
        created_at,
        completed_at: None,
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Deferred,
        input: serde_json::json!({"work_item_id": "work-a"}),
        output: serde_json::json!({
            "envelope": {
                "result": {
                    "completion_request_id": "completion-request-a"
                }
            }
        }),
        summary: "Awaiting the final operator-facing completion report.".into(),
        call_binding: None,
        invocation_surface: None,
    }
}

fn task(id: &str, status: TaskStatus) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        kind: TaskKind::CommandTask,
        status,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work-task".into()),
        summary: Some("transition task".into()),
        detail: None,
        recovery: None,
    }
}

fn message(id: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "agent-a",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        crate::types::MessageBody::Text {
            text: "transition message index sentinel".into(),
        },
    );
    message.id = id.into();
    message
}

fn execution_admission(
    message_id: &str,
    attempt_id: &str,
    work_item_id: &str,
) -> ExecutionProtocolTransition {
    let mut bootstrap = ExecutionProtocolState::empty("agent-a");
    bootstrap.work_items.insert(
        work_item_id.into(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Runnable {
                generation: 1,
                recovery_ref: None,
            },
        },
    );
    ExecutionProtocolTransition {
        bootstrap: Some(bootstrap),
        commands: vec![ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt: ExecutionAttempt {
                input_projection: None,
                attempt_id: attempt_id.into(),
                agent_id: "agent-a".into(),
                source_message_id: Some(message_id.into()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: message_id.into(),
                    },
                    generation: 1,
                },
                binding: ExecutionBinding::WorkItem {
                    work_item_id: work_item_id.into(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::System,
                    trust: ExecutionTrust::RuntimeInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: 1,
                    work_item_source_revision: Some(1),
                    work_item_generation: Some(1),
                    rejoin: None,
                    agent_control_revision: 1,
                    host_registry_revision: 1,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: None,
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: "2026-08-01T00:00:00Z".into(),
                terminal_at: None,
            },
        }))],
    }
}
