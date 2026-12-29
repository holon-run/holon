use std::{collections::BTreeSet, sync::Arc};

use anyhow::{Context, Result};

use super::*;
use crate::{
    config::{AppConfig, ModelRef},
    host::RuntimeHost,
    runtime::{
        provider_recovery,
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputQueryRead,
            InputWindowSelector, RecoveryBranchStop,
        },
        resident_work::WorkCaptureRequest,
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
        tests::support::{context_config, isolate_test_user_home, tempdir, StubProvider},
    },
    runtime_db::{
        cached_scoped_evidence_reader::ScopedEvidenceReadError,
        evidence::append_message_tx,
        input_evidence_snapshot::{
            register_committed_input_evidence_tx, CanonicalInputEvidence,
            ConstructorQuarantineSource, InputEvidenceLoadRequest, InputWindowRequest,
        },
        input_preparation::turn_inputs::TurnInputSelector,
        repositories::upsert_turn_record_tx,
    },
    types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord, TaskStatus,
        ToolExecutionRecord, ToolExecutionStatus, TurnRecord, TurnTerminalKind,
        TurnTerminalSummary, TurnTriggerSummary,
    },
};

fn stage5_fixture() -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "stage5-agent",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("stage5-reply")),
        "stage5-agent".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    (home, runtime)
}

async fn seed_six_context_turns(runtime: &RuntimeHandle, prefix: &str) -> Result<Key> {
    let scope = {
        let mutation = runtime.begin_mutation().await?;
        mutation.input_evidence_scope()
    };
    runtime.inner.runtime_db.transaction(|tx| {
        for idx in 1..=6_u64 {
            let turn_id = format!("{prefix}-ctx-turn-{idx}");
            let mut turn = TurnRecord::new(&scope.agent_id, &turn_id, idx);
            turn.created_at = chrono::Utc::now() + chrono::Duration::seconds(idx as i64);
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[CanonicalInputEvidence::Turn(turn)],
            )?;
        }
        Ok(())
    })?;
    let mut mutation = runtime.begin_mutation().await?;
    mutation.unprepare_input_evidence_fixture().await?;
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let mut ctx_request = InputEvidenceLoadRequest {
        query: None,
        windows: vec![InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: 6,
        }],
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit,
        byte_limit,
    };
    crate::runtime::scheduler::include_scheduler_brief_window(&mut ctx_request.windows);
    mutation
        .prepare_owner_input_request(&ctx_request, 2)
        .await?;
    mutation
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await?;
    mutation
        .prepare_owner_task_request(&crate::runtime::task_reads::active_task_request())
        .await?;
    let turn6 = Key::new(Family::Turn, format!("{prefix}-ctx-turn-6"));
    assert!(mutation.capture_input_evidence()?.lookup(&turn6)?.is_some());
    Ok(turn6)
}

#[tokio::test]
async fn turn_barrier_and_terminal_inputs_preserve_context_publication_on_preparation_readers(
) -> Result<()> {
    let (_home, runtime) = stage5_fixture();
    // Seed 6 historical turns (`turn_index = 1..=6`), claim and start an active
    // turn (`turn_index = 7`), and publish the 6-turn `GlobalTurns` window on
    // `AgentSnapshot.input_evidence` before exercising `turn_barrier`.
    let _ = seed_six_context_turns(&runtime, "stage5-barrier").await?;

    let prompt = runtime
        .enqueue(MessageEnvelope::new(
            "stage5-agent",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "stage5-active-turn".into(),
            },
        ))
        .await?;
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("expected scheduled operator prompt");
    };
    let (turn_id, turn_index) = runtime
        .begin_dispatch_turn(
            &scheduled.message,
            None,
            None,
            scheduled
                .dispatch_plan
                .execution_admission_provenance
                .clone(),
            &scheduled.dispatch_plan.prior_closure,
        )
        .await?;

    let turn6_key = Key::new(Family::Turn, "stage5-barrier-ctx-turn-6");
    {
        let mut mutation = runtime.begin_mutation().await?;
        let (roots, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let mut ctx_request = InputEvidenceLoadRequest {
            query: None,
            windows: vec![InputWindowRequest {
                selector: InputWindowSelector::GlobalTurns,
                limit: 7,
            }],
            mandatory_roots: roots,
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        crate::runtime::scheduler::include_scheduler_brief_window(&mut ctx_request.windows);
        mutation
            .prepare_owner_input_request(&ctx_request, 2)
            .await?;
        assert!(mutation
            .capture_input_evidence()?
            .lookup(&turn6_key)?
            .is_some());
    }

    // Exercise set_current_turn_external_side_effect_possible(true) -> tool_result_barrier
    // -> set_current_turn_external_side_effect_possible(false) -> prepare_terminal_inputs
    // across both warm and evicted VersionedEvidenceCache passes.
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation
            .set_current_turn_external_side_effect_possible(
                crate::tool::names::EXEC_COMMAND,
                true,
                Some((&turn_id, "call-stage5-1")),
            )
            .await?;
        assert!(
            mutation
                .capture_input_evidence()?
                .lookup(&turn6_key)?
                .is_some(),
            "set_current_turn_external_side_effect_possible(true) must not wipe out 6-turn context window"
        );

        let tool_record = ToolExecutionRecord {
            id: "tool-stage5-barrier".into(),
            agent_id: "stage5-agent".into(),
            work_item_id: None,
            turn_index,
            turn_id: Some(turn_id.clone()),
            tool_name: crate::tool::names::EXEC_COMMAND.into(),
            created_at: chrono::Utc::now(),
            completed_at: Some(chrono::Utc::now()),
            duration_ms: 5,
            authority_class: AuthorityClass::OperatorInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({"cmd": "true"}),
            output: serde_json::json!({"exit_code": 0}),
            summary: "ok".into(),
            call_binding: None,
            invocation_surface: None,
        };
        runtime.inner.runtime_db.evidence_cache().clear_all();
        let barrier_cold = mutation
            .tool_result_barrier(&tool_record)
            .await?
            .context("expected active side-effect barrier turn")?;
        let barrier_warm = mutation
            .tool_result_barrier(&tool_record)
            .await?
            .context("expected active side-effect barrier turn on warm cache")?;
        assert_eq!(barrier_cold, barrier_warm);
        assert!(barrier_cold.external_side_effect_possible);
        assert_eq!(
            barrier_cold.external_side_effect_tool_call_id.as_deref(),
            Some("call-stage5-1")
        );

        mutation
            .set_current_turn_external_side_effect_possible(
                crate::tool::names::EXEC_COMMAND,
                false,
                None,
            )
            .await?;
        assert!(mutation.tool_result_barrier(&tool_record).await?.is_none());
        assert!(
            mutation
                .capture_input_evidence()?
                .lookup(&turn6_key)?
                .is_some(),
            "turn_barrier lifecycle must preserve all 6 context turns on AgentSnapshot.input_evidence"
        );

        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let terminal_request = InputEvidenceLoadRequest {
            query: Some(InputQueryRead {
                selection: Default::default(),
                ledger: runtime.inner.input_evidence_budget.clone(),
            }),
            windows: Vec::new(),
            mandatory_roots: Default::default(),
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        let selector = TurnInputSelector {
            turn_id: &turn_id,
            source_message_id: Some(&prompt.id),
        };
        runtime.inner.runtime_db.evidence_cache().clear_all();
        let (members_cold, inputs_cold) =
            mutation.prepare_terminal_inputs(&terminal_request, &selector)?;
        let (members_warm, inputs_warm) =
            mutation.prepare_terminal_inputs(&terminal_request, &selector)?;
        assert_eq!(members_cold.turns, vec![turn_id.clone()]);
        assert_eq!(members_cold.turns, members_warm.turns);
        assert_eq!(members_cold.messages, members_warm.messages);
        assert!(inputs_cold
            .lookup(&Key::new(Family::Turn, &turn_id))?
            .is_some());
        assert!(inputs_warm
            .lookup(&Key::new(Family::Turn, &turn_id))?
            .is_some());
        assert!(
            mutation
                .capture_input_evidence()?
                .lookup(&turn6_key)?
                .is_some(),
            "prepare_terminal_inputs on preparation_readers must preserve published context windows"
        );
    }
    Ok(())
}

#[tokio::test]
async fn task_birth_session_run_once_and_tool_bodies_work_without_resident_input_evidence_and_preserve_context_windows(
) -> Result<()> {
    let (_home, runtime) = stage5_fixture();
    let pre_session = runtime
        .enqueue(MessageEnvelope::new(
            "stage5-agent",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "pre-session-history".into(),
            },
        ))
        .await?;
    let turn6_key = seed_six_context_turns(&runtime, "stage5-runonce").await?;
    // Ensure `current.query` is already initialized so `begin_task_birth_session`
    // exercises the pure held-owner path without touching `AgentSnapshot.input_evidence`.
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation.prepare_current_query(None).await?;
    }
    let root_before = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("expected published root before begin_task_birth_session")?;

    let (_, session) = runtime.begin_task_birth_session().await?;
    let root_after = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("expected published root after begin_task_birth_session")?;
    assert!(
        Arc::ptr_eq(&root_before, &root_after),
        "begin_task_birth_session must not mutate or replace Ready AgentSnapshot"
    );
    {
        let mutation = runtime.begin_mutation().await?;
        assert!(
            mutation
                .capture_input_evidence()?
                .lookup(&turn6_key)?
                .is_some(),
            "begin_task_birth_session must preserve all 6 context turns on AgentSnapshot.input_evidence"
        );
    }

    // Emit born Message, born large ExecCommand ToolExecution, and born Task + status Message.
    let born_msg = runtime
        .enqueue(MessageEnvelope::new(
            "stage5-agent",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "born-in-session".into(),
            },
        ))
        .await?;
    let task = TaskRecord {
        id: "stage5-born-task".into(),
        agent_id: "stage5-agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Queued,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    let mut status_msg = MessageEnvelope::new(
        "stage5-agent",
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "command finished cleanly".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    status_msg.task_id = Some(task.id.clone());
    status_msg.metadata = Some(serde_json::json!({
        "task_id": task.id,
        "task_kind": "command_task",
        "task_status": "completed",
    }));
    runtime
        .persist_task_transition_with_message(&task, "task_queued", &status_msg)
        .await?;

    let tool = ToolExecutionRecord {
        id: "stage5-born-tool".into(),
        agent_id: "stage5-agent".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: chrono::Utc::now(),
        completed_at: Some(chrono::Utc::now()),
        duration_ms: 12,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd": "echo hi"}),
        output: serde_json::json!({
            "blob": "x".repeat(16 * 1024),
            "result": {"task_handle": {"task_id": task.id}},
        }),
        summary: "promoted".into(),
        call_binding: None,
        invocation_surface: None,
    };
    runtime.persist_tool_execution_evidence(&tool).await?;

    // Explicitly drop `AgentSnapshot.input_evidence = None` and corrupt the
    // pre-session message payload in SQLite to prove `RunOnceRead` uses only the
    // fenced DEFERRED `BIRTH_ROWS` cut + VersionedEvidenceCache!
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation.unprepare_input_evidence_fixture().await?;
        assert!(mutation.capture_published_root()?.input_evidence.is_none());
    }
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            r#"UPDATE messages SET payload_json='{"corrupted_schema":true}' WHERE evidence_id=?1"#,
            [&pre_session.id],
        )?;
        Ok(())
    })?;

    runtime.inner.runtime_db.evidence_cache().clear_all();
    let cold_statuses = runtime.capture_run_once_statuses(&session)?;
    let warm_statuses = runtime.capture_run_once_statuses(&session)?;
    assert_eq!(
        cold_statuses
            .messages()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>(),
        vec![born_msg.id.clone(), status_msg.id.clone()]
    );
    assert_eq!(
        cold_statuses
            .messages()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>(),
        warm_statuses
            .messages()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        cold_statuses.task_output_status(&task.id)?,
        TaskStatus::Completed
    );
    assert_eq!(
        warm_statuses.task_output_status(&task.id)?,
        TaskStatus::Completed
    );

    let tools = runtime.run_once_tools(&warm_statuses)?;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].id, tool.id);
    assert_eq!(tools[0].output["blob"], tool.output["blob"]);

    let (read, prepared_outputs) = runtime.prepare_run_once_task_outputs(&session).await?;
    let rendered = runtime
        .render_run_once_task_outputs(prepared_outputs)
        .await?;
    assert_eq!(read.task_ids()?.collect::<Vec<_>>(), vec![task.id.as_str()]);
    assert_eq!(rendered.snapshots.len(), 1);
    assert_eq!(rendered.snapshots[0].status, TaskStatus::Completed);
    Ok(())
}

#[tokio::test]
async fn task_result_recovery_and_cross_domain_revision_fences_decouple_from_resident_input_evidence(
) -> Result<()> {
    let (_home, runtime) = stage5_fixture();
    let turn6_key = seed_six_context_turns(&runtime, "stage5-recovery").await?;

    let mut recovery_msg = MessageEnvelope::new(
        "stage5-agent",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task_result_recovery".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "task result recovery wake".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    recovery_msg
        .source_refs
        .insert("task_result_owner_key".into(), "agent_lifecycle".into());
    let recovery_msg = runtime.enqueue(recovery_msg).await?;

    // Verify `prepare_outstanding_recovery_message_id` preserves the 6-turn
    // context publication AND still succeeds when `AgentSnapshot.input_evidence = None`.
    {
        let mut mutation = runtime.begin_mutation().await?;
        let found = crate::runtime::task_result_recovery::prepare_outstanding_recovery_message_id(
            &runtime,
            &mut mutation,
            None,
            "agent_lifecycle",
        )
        .await?
        .context("expected outstanding task_result_recovery message")?;
        assert_eq!(found.id(), recovery_msg.id);
        assert!(
            mutation
                .capture_input_evidence()?
                .lookup(&turn6_key)?
                .is_some(),
            "prepare_outstanding_recovery_message_id must preserve 6-turn context window"
        );

        mutation.unprepare_input_evidence_fixture().await?;
        assert!(mutation.capture_published_root()?.input_evidence.is_none());
        runtime.inner.runtime_db.evidence_cache().clear_all();
        let found_without_resident =
            crate::runtime::task_result_recovery::prepare_outstanding_recovery_message_id(
                &runtime,
                &mut mutation,
                None,
                "agent_lifecycle",
            )
            .await?
            .context("expected outstanding message with input_evidence = None")?;
        assert_eq!(found_without_resident.id(), recovery_msg.id);
    }

    // Verify cross-domain `work_domain_current` and `task_domain_current`
    // revision drift is rejected under an unchanged `control_revision`.
    let mutation = runtime.begin_mutation().await?;
    let root = mutation.capture_published_root()?;
    let work_rev = root.work.as_ref().unwrap().coverage().revision;
    let task_rev = root.tasks.as_ref().unwrap().coverage().revision;
    let roots = BTreeSet::from([Key::new(Family::Message, &recovery_msg.id)]);

    let work_err = mutation
        .capture_scoped_input_roots_read(
            "stage5.test_work_fence",
            roots.clone(),
            Default::default(),
            false,
            Some(work_rev + 1),
            Some(task_rev),
        )
        .unwrap_err();
    assert!(
        matches!(
            work_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::WorkPublicationMismatch { .. })
        ),
        "expected WorkPublicationMismatch, got: {work_err:#}"
    );

    let task_err = mutation
        .capture_scoped_input_roots_read(
            "stage5.test_task_fence",
            roots,
            Default::default(),
            false,
            Some(work_rev),
            Some(task_rev + 1),
        )
        .unwrap_err();
    assert!(
        matches!(
            task_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::TaskPublicationMismatch { .. })
        ),
        "expected TaskPublicationMismatch, got: {task_err:#}"
    );
    Ok(())
}

#[tokio::test]
async fn provider_recovery_scoped_absence_and_4976_constructor_eager_isolation_hold() -> Result<()>
{
    // Part 1: Scoped branch-local `RecoveryBranchStop::TerminalDoesNotPermitRecovery`
    // records `RecoverySourceAbsence` for the recovery message without poisoning an
    // independent strict lookup of the target completed Turn, while `AgentSnapshot.input_evidence` is `None`.
    let (_home, runtime) = stage5_fixture();
    let (completed_turn_id, recovery_msg_id) = {
        let mut mutation = runtime.begin_mutation().await?;
        let scope = mutation.input_evidence_scope();
        let src = MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "completed-source".into(),
            },
        );
        let turn_id = "turn-stage5-completed-nonrecoverable".to_owned();
        let mut recovery = MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "recover unproven source".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        recovery.causation_id = Some(src.id.clone());
        recovery
            .source_refs
            .insert("source_message_id".into(), src.id.clone());
        recovery
            .source_refs
            .insert("source_turn_id".into(), turn_id.clone());
        recovery.metadata = Some(serde_json::json!({
            "provider_recovery": {
                "fallback_model_ref": ModelRef::parse("openai/gpt-5.4").unwrap(),
                "source_turn_id": turn_id,
                "source_message_id": src.id,
                "source_terminal_kind": TurnTerminalKind::DeferredToFallback,
                "source_round": 1,
            }
        }));
        let recovery_id = recovery.id.clone();
        runtime.inner.runtime_db.transaction(|tx| {
            let (src, _) = append_message_tx(tx, &src)?;
            let (recovery, _) = append_message_tx(tx, &recovery)?;
            let mut turn = TurnRecord::new(&scope.agent_id, &turn_id, 1);
            turn.trigger = Some(TurnTriggerSummary::from_message(&src));
            turn.input_message_ids = vec![src.id.clone()];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: chrono::Utc::now(),
                duration_ms: 1,
            });
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(src),
                    CanonicalInputEvidence::Turn(turn),
                    CanonicalInputEvidence::Message(recovery),
                ],
            )?;
            Ok(())
        })?;
        mutation.unprepare_input_evidence_fixture().await?;
        (turn_id, recovery_id)
    };

    {
        let mutation = runtime.begin_mutation().await?;
        assert!(mutation.capture_published_root()?.input_evidence.is_none());
        runtime.inner.runtime_db.evidence_cache().clear_all();
        let cold = mutation.capture_scoped_input_roots_read(
            "stage5.recovery_branch_stop",
            BTreeSet::from([
                Key::new(Family::Message, &recovery_msg_id),
                Key::new(Family::Turn, &completed_turn_id),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let warm = mutation.capture_scoped_input_roots_read(
            "stage5.recovery_branch_stop",
            BTreeSet::from([
                Key::new(Family::Message, &recovery_msg_id),
                Key::new(Family::Turn, &completed_turn_id),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let absence = cold
            .recovery_source_absences
            .get(&recovery_msg_id)
            .context("expected scoped RecoverySourceAbsence on non-recoverable terminal")?;
        assert_eq!(
            absence.stop,
            Some(RecoveryBranchStop::TerminalDoesNotPermitRecovery(
                TurnTerminalKind::Completed
            ))
        );
        assert_eq!(cold.recovery_source_absences, warm.recovery_source_absences);
        assert!(
            provider_recovery::captured_turn(&warm, &completed_turn_id)?.is_some(),
            "branch-local RecoveryBranchStop must never mark the target Turn globally absent on a strict path"
        );
    }

    // Part 2: Steady-state runtime missing strict reference returns a typed error
    // without isolating the live agent, while cold constructor startup (#4976)
    // eagerly isolates that broken agent with `StrictInputEvidenceReferenceMissing`.
    let host_dir = tempdir()?;
    std::fs::write(
        host_dir.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut cfg = AppConfig::load_with_home(Some(host_dir.path().to_path_buf()))?;
    cfg.user_home_dir = Some(host_dir.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(cfg, Arc::new(StubProvider::new("ok")))?;
    let default_id = host.config().default_agent_id.clone();
    let host_rt = host.default_runtime().await?;
    let broken_turn_id = "turn-stage5-missing-strict-source";
    {
        let mutation = host_rt.begin_mutation().await?;
        let scope = mutation.input_evidence_scope();
        let src = MessageEnvelope::new(
            &default_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "will-vanish-without-tombstone".into(),
            },
        );
        let src_id = src.id.clone();
        host.runtime_db().transaction(|tx| {
            let (src, _) = append_message_tx(tx, &src)?;
            let mut turn = TurnRecord::new(&default_id, broken_turn_id, 1);
            turn.trigger = Some(TurnTriggerSummary::from_message(&src));
            turn.input_message_ids = vec![src.id.clone()];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: chrono::Utc::now(),
                duration_ms: 1,
            });
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(src),
                    CanonicalInputEvidence::Turn(turn),
                ],
            )?;
            Ok(())
        })?;
        host.runtime_db().connection()?.execute(
            "DELETE FROM messages WHERE agent_id=?1 AND evidence_id=?2",
            rusqlite::params![default_id, src_id],
        )?;

        let steady_err = mutation
            .capture_scoped_input_roots_read(
                "stage5.steady_missing_strict_ref",
                BTreeSet::from([Key::new(Family::Turn, broken_turn_id)]),
                Default::default(),
                false,
                None,
                None,
            )
            .unwrap_err();
        assert!(
            steady_err
                .downcast_ref::<crate::runtime::AgentRecoveryConstructorQuarantine>()
                .is_none(),
            "steady-state scoped read must return typed error without constructor quarantine: {steady_err:#}"
        );
    }
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&default_id)?
            .context("default agent identity missing")?
            .status,
        crate::types::AgentRegistryStatus::Active,
        "steady-state error must not quarantine or retire the running agent"
    );

    let saved_cfg = host.config().as_ref().clone();
    host.shutdown().await?;
    drop(host_rt);
    drop(host);

    let lease =
        crate::runtime_db::RuntimeDbLock::try_lock(saved_cfg.runtime_db_maintenance_lock_path())?;
    let startup_err =
        RuntimeHost::prepare_runtime_storage_with_maintenance_lease(&saved_cfg, &lease)
            .expect_err("#4976 constructor must eagerly validate mandatory roots at startup");
    let quarantine = startup_err
        .downcast_ref::<crate::runtime::AgentRecoveryConstructorQuarantine>()
        .context("expected certified #4976 AgentRecoveryConstructorQuarantine on startup")?;
    assert_eq!(quarantine.agent_id, default_id);
    assert_eq!(
        quarantine.kind,
        ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing
    );
    Ok(())
}
