use super::*;
use crate::{
    runtime::{
        resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey, InputEvidenceReadError},
        tests::support::{context_config, isolate_test_user_home, CountingProvider},
    },
    runtime_db::{
        evidence::{insert_brief_evidence_tx, insert_tool_evidence_tx},
        input_evidence_snapshot::{
            prune_input_evidence_for_test_tx, register_committed_input_evidence_tx,
            CanonicalInputEvidence,
        },
        repositories::upsert_turn_record_tx,
    },
    runtime_error::{describe_runtime_error, RuntimeErrorDomain},
    types::{
        AdmissionContext, AuthorityClass, BriefKind, BriefRecord, MessageBody,
        MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        QueueEntryStatus, ToolExecutionRecord, ToolExecutionStatus, TurnRecord, TurnTriggerSummary,
    },
};
use rusqlite::params;
use tempfile::tempdir;

fn operator_prompt(text: impl Into<String>) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    )
}

fn open_runtime(home: &std::path::Path, workspace: &std::path::Path) -> RuntimeHandle {
    let runtime = RuntimeHandle::new(
        "default",
        home.to_path_buf(),
        workspace.to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    runtime
}

async fn seed_queued_pair_with_pruned_turn_evidence(
    home: &std::path::Path,
    workspace: &std::path::Path,
    missing_family: InputEvidenceFamily,
) -> (MessageEnvelope, MessageEnvelope, String) {
    let runtime = open_runtime(home, workspace);
    let blocked = runtime
        .enqueue(operator_prompt(format!(
            "blocked by missing {}",
            missing_family.as_str()
        )))
        .await
        .unwrap();
    let valid = runtime
        .enqueue(operator_prompt("valid queued operator input"))
        .await
        .unwrap();
    let scope = {
        let mutation = runtime.begin_mutation().await.unwrap();
        mutation.input_evidence_scope()
    };
    let at = runtime.now();
    let turn_id = format!("turn-missing-{}", missing_family.as_str());
    let mut turn = TurnRecord::new("default", &turn_id, 1);
    turn.created_at = at;
    turn.trigger = Some(TurnTriggerSummary::from_message(&blocked));
    turn.input_message_ids = vec![blocked.id.clone()];

    let missing_id = match missing_family {
        InputEvidenceFamily::ToolExecution => {
            let tool = ToolExecutionRecord {
                id: "tool-missing-evidence-5660".into(),
                agent_id: "default".into(),
                work_item_id: None,
                turn_index: 1,
                turn_id: Some(turn_id.clone()),
                tool_name: "ExecCommand".into(),
                created_at: at,
                completed_at: Some(at),
                duration_ms: 10,
                authority_class: AuthorityClass::OperatorInstruction,
                status: ToolExecutionStatus::Success,
                input: serde_json::json!({ "command": "echo ok" }),
                output: serde_json::json!({ "exit_status": 0 }),
                summary: "completed command".into(),
                call_binding: None,
                invocation_surface: None,
            };
            turn.tool_execution_ids = vec![tool.id.clone()];
            let key = InputEvidenceKey::new(InputEvidenceFamily::ToolExecution, &tool.id);
            runtime
                .runtime_db()
                .transaction(|tx| {
                    insert_tool_evidence_tx(tx, &tool)?;
                    upsert_turn_record_tx(tx, &turn)?;
                    register_committed_input_evidence_tx(
                        tx,
                        &scope,
                        &[
                            CanonicalInputEvidence::ToolExecution(tool.clone()),
                            CanonicalInputEvidence::Turn(turn.clone()),
                        ],
                    )?;
                    prune_input_evidence_for_test_tx(tx, &scope, std::slice::from_ref(&key))?;
                    Ok(())
                })
                .unwrap();
            let remaining: i64 = runtime
                .runtime_db()
                .connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM tool_executions WHERE agent_id = 'default' AND evidence_id = ?1",
                    params![tool.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0, "referenced tool_execution row must be absent");
            tool.id
        }
        InputEvidenceFamily::Brief => {
            let mut brief = BriefRecord::new(
                "default",
                BriefKind::Result,
                "pruned mandatory brief",
                Some(blocked.id.clone()),
                None,
            );
            brief.id = "brief-missing-evidence-5660".into();
            brief.turn_index = Some(1);
            brief.turn_id = Some(turn_id.clone());
            brief.created_at = at;
            turn.produced_brief_ids = vec![brief.id.clone()];
            let key = InputEvidenceKey::new(InputEvidenceFamily::Brief, &brief.id);
            runtime
                .runtime_db()
                .transaction(|tx| {
                    insert_brief_evidence_tx(tx, &brief)?;
                    upsert_turn_record_tx(tx, &turn)?;
                    register_committed_input_evidence_tx(
                        tx,
                        &scope,
                        &[
                            CanonicalInputEvidence::Brief(brief.clone()),
                            CanonicalInputEvidence::Turn(turn.clone()),
                        ],
                    )?;
                    prune_input_evidence_for_test_tx(tx, &scope, std::slice::from_ref(&key))?;
                    Ok(())
                })
                .unwrap();
            let remaining: i64 = runtime
                .runtime_db()
                .connection()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM briefs WHERE agent_id = 'default' AND evidence_id = ?1",
                    params![brief.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0, "referenced brief row must be absent");
            brief.id
        }
        other => panic!("unsupported missing evidence family in test fixture: {other:?}"),
    };

    drop(runtime);
    (blocked, valid, missing_id)
}

#[tokio::test]
async fn missing_tool_execution_evidence_quarantines_queue_head_and_advances_valid_next() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let (blocked, valid, missing_tool_id) = seed_queued_pair_with_pruned_turn_evidence(
        dir.path(),
        workspace.path(),
        InputEvidenceFamily::ToolExecution,
    )
    .await;

    let runtime = open_runtime(dir.path(), workspace.path());

    // Confirm the real plan_message path raises MissingMandatory(ToolExecution)
    // and maps to the actionable non-retryable storage descriptor.
    {
        let executor = SchedulerDecisionExecutor::new(&runtime);
        let candidate = {
            let guard = runtime.begin_mutation().await.unwrap();
            QueueCandidate {
                message: blocked.clone(),
                selection: None,
                prior_state: guard.state.clone(),
                wait_obligation: false,
                provider_parked: Default::default(),
            }
        };
        let ControlFlow::Continue(source) =
            executor.prepare_message_source(&candidate).await.unwrap()
        else {
            panic!("queued operator input should prepare source before planning");
        };
        let Err(error) = executor.plan_message(candidate, source).await else {
            panic!("plan_message must fail when referenced tool_execution row is absent");
        };
        assert_eq!(
            error.downcast_ref::<InputEvidenceReadError>(),
            Some(&InputEvidenceReadError::MissingMandatory(
                InputEvidenceKey::new(InputEvidenceFamily::ToolExecution, &missing_tool_id)
            ))
        );
        let descriptor = describe_runtime_error(&error);
        assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
        assert_eq!(descriptor.code, "input_evidence_tool_execution_missing");
        assert!(!descriptor.retryable);
        assert_eq!(
            descriptor.safe_context.get("tool_execution_id"),
            Some(&missing_tool_id)
        );
    }

    // Attempt 1 through real scheduler poll -> prepare_message -> plan_message.
    assert!(matches!(
        SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::AuthorityBlocked
    ));
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&blocked.id)
            .unwrap()
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Queued)
    );
    assert!(runtime
        .storage()
        .read_recent_events(usize::MAX)
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "scheduler_queue_head_deferred"
                && event.data["message_id"] == blocked.id
                && event.data["reason"] == "mandatory_tool_execution_evidence_missing"
                && event.data["attempt"] == 1
        }));
    drop(runtime);

    // Reopen across restart and drive attempts 2 and 3 through real poll().
    let reopened = open_runtime(dir.path(), workspace.path());
    assert!(matches!(
        SchedulerDecisionExecutor::new(&reopened)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::AuthorityBlocked
    ));
    assert_eq!(
        reopened
            .inner
            .runtime_db
            .queue_entries()
            .latest(&blocked.id)
            .unwrap()
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Queued)
    );

    // Attempt 3 reaches QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS and quarantines blocked.
    assert_eq!(QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS, 3);
    assert!(matches!(
        SchedulerDecisionExecutor::new(&reopened)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::Idle
    ));
    assert_eq!(
        reopened
            .inner
            .runtime_db
            .queue_entries()
            .latest(&blocked.id)
            .unwrap()
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Quarantined)
    );
    assert!(reopened
        .storage()
        .read_recent_events(usize::MAX)
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "scheduler_queue_head_quarantined"
                && event.data["message_id"] == blocked.id
                && event.data["reason"] == "mandatory_tool_execution_evidence_missing"
                && event.data["attempt"] == QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS
        }));

    // Next real poll advances to the subsequent valid queued operator input.
    let poll = SchedulerDecisionExecutor::new(&reopened)
        .poll()
        .await
        .unwrap();
    let RunLoopPoll::Message(scheduled) = poll else {
        panic!("valid queued input should be scheduled after quarantining blocked queue head");
    };
    assert_eq!(scheduled.message.id, valid.id);
}

#[tokio::test]
async fn missing_non_tool_execution_mandatory_evidence_does_not_quarantine_queue_head() {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let (blocked, valid, missing_brief_id) = seed_queued_pair_with_pruned_turn_evidence(
        dir.path(),
        workspace.path(),
        InputEvidenceFamily::Brief,
    )
    .await;

    let runtime = open_runtime(dir.path(), workspace.path());
    let Err(error) = SchedulerDecisionExecutor::new(&runtime).poll().await else {
        panic!("non-ToolExecution MissingMandatory must propagate instead of quarantining");
    };
    assert_eq!(
        error.downcast_ref::<InputEvidenceReadError>(),
        Some(&InputEvidenceReadError::MissingMandatory(
            InputEvidenceKey::new(InputEvidenceFamily::Brief, &missing_brief_id)
        ))
    );
    assert_ne!(
        describe_runtime_error(&error).code,
        "input_evidence_tool_execution_missing"
    );

    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&blocked.id)
            .unwrap()
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Queued)
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&valid.id)
            .unwrap()
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Queued)
    );
    let events = runtime.storage().read_recent_events(usize::MAX).unwrap();
    assert!(!events.iter().any(|event| {
        matches!(
            event.kind.as_str(),
            "scheduler_queue_head_deferred" | "scheduler_queue_head_quarantined"
        )
    }));
}
