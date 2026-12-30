use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};

async fn fixture() -> Result<(tempfile::TempDir, RuntimeHandle)> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    Ok((home, runtime))
}
fn recovery(owner: &str, subsystem: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: subsystem.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "actual active Queue source".into(),
        },
    );
    message
        .source_refs
        .insert("task_result_owner_key".into(), owner.into());
    message
}

#[tokio::test]
async fn outstanding_recovery_uses_only_captured_active_sources_after_tables_removed() -> Result<()>
{
    let (_home, runtime) = fixture().await?;
    let first = recovery("owner-a", "task_result_recovery");
    let first_id = first.id.clone();
    runtime.enqueue(first).await?;
    runtime
        .enqueue(recovery("owner-a", "other_subsystem"))
        .await?;
    let second = recovery("owner-b", "task_result_recovery");
    let second_id = second.id.clone();
    runtime.enqueue(second).await?;
    let (first, second) = {
        let mut mutation = runtime.begin_mutation().await?;
        (
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, "owner-a")
                .await?
                .context("actual first source")?,
            prepare_outstanding_recovery_message_id(&runtime, &mut mutation, None, "owner-b")
                .await?
                .context("actual second source")?,
        )
    };
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("DROP TABLE queue_entries;DROP TABLE messages")?;
        Ok(())
    })?;
    assert_eq!(first.id(), first_id);
    assert_eq!(second.id(), second_id);
    assert_eq!(
        outstanding(&first._inputs, &first._queue, None, "owner-a")?,
        Some(first_id.as_str())
    );
    assert_eq!(
        outstanding(&second._inputs, &second._queue, None, "owner-b")?,
        Some(second_id.as_str())
    );
    let mut first = first;
    first._inputs.messages.remove(&first_id);
    assert!(
        outstanding(&first._inputs, &first._queue, None, "owner-a").is_err(),
        "missing selected body is not an empty active queue"
    );
    Ok(())
}

#[tokio::test]
async fn recovery_queue_rejects_malformed_source_without_size_quota() -> Result<()> {
    let (_home, runtime) = fixture().await?;
    let source = recovery("owner", "task_result_recovery");
    let id = source.id.clone();
    runtime.enqueue(source).await?;
    let mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    runtime.inner.runtime_db.transaction(|tx| {
        let normal = queue_observation_tx(tx, &scope, &mutation.state, None, None)?;
        assert_eq!(normal.ids, vec![id.clone()]);
        Ok(())
    })?;
    runtime.inner.runtime_db.transaction(|tx| {
        let huge = "q".repeat(512 * 1024);
        // Inject corruption below the JSON expression index, not through it.
        tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
        tx.execute(
            "UPDATE messages SET message_id=?1,payload_json='{' WHERE message_id=?2",
            params![huge, id],
        )?;
        tx.execute(
            "UPDATE queue_entries SET message_id=?1 WHERE message_id=?2",
            params![huge, id],
        )?;
        let error = queue_observation_tx(tx, &scope, &mutation.state, None, None)
            .err()
            .context("oversize rejected")?;
        assert!(
            !(matches!(
                error.downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>(),
                Some(
                    crate::runtime_db::task_snapshot::TaskSnapshotError::ResourceExhausted(
                        "recovery Queue adapter"
                    )
                )
            ))
        );
        Ok(())
    })?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn task_recovery_read_and_outstanding_message_skip_parent_turn_tool_and_transcript_closures(
) -> Result<()> {
    use crate::runtime::{
        resident_input_evidence::ObservedWorkExecution,
        scheduler_executor,
        tests::support::{terminal_transition_from_started_turn, LifecycleHarness},
    };
    use crate::types::{
        AdmissionContext, MessageDeliverySurface, TaskKind, TaskRecord, TaskStatus,
        ToolExecutionRecord, ToolExecutionStatus, TranscriptEntry, TranscriptEntryKind,
        WorkItemPlanStatus,
    };

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let work = runtime
        .create_work_item(
            "heavy parent turn recovery owner".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await?;
    runtime.pick_work_item(work.id.clone()).await?;

    // 1. Run and finish a parent Turn with persisted Transcript + ToolExecution
    //    children so `parent_turn_id` owns real historical closure edges.
    let mut prompt = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "seed heavy parent turn".into(),
        },
    );
    prompt.work_item_id = Some(work.id.clone());
    runtime.enqueue(prompt).await?;
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await?
    else {
        anyhow::bail!("expected parent prompt claim");
    };
    let (parent_turn_id, _) = runtime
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
    runtime
        .record_incoming_transcript_entry(&scheduled.message)
        .await?;
    runtime
        .persist_transcript_evidence(&TranscriptEntry::new(
            "default",
            TranscriptEntryKind::AssistantRound,
            Some(0),
            Some(scheduled.message.id.clone()),
            serde_json::json!({
                "turn_id": parent_turn_id,
                "work_item_id": work.id,
                "text": "completed parent turn",
            }),
        ))
        .await?;
    let mut started_source = scheduled.message.clone();
    started_source.turn_id = Some(parent_turn_id.clone());
    let mut terminal = terminal_transition_from_started_turn(runtime, &started_source);
    let mut seeded_tools = Vec::new();
    for idx in 0..8 {
        let tool_id = format!("heavy-parent-tool-{idx}");
        terminal
            .turn_record
            .tool_execution_ids
            .push(tool_id.clone());
        seeded_tools.push(ToolExecutionRecord {
            id: tool_id,
            agent_id: "default".into(),
            work_item_id: Some(work.id.clone()),
            turn_index: terminal.turn_record.turn_index,
            turn_id: Some(parent_turn_id.clone()),
            tool_name: "ReadFile".into(),
            created_at: harness.now(),
            completed_at: Some(harness.now()),
            duration_ms: 5,
            authority_class: AuthorityClass::OperatorInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!({ "path": format!("file-{idx}.rs") }),
            output: serde_json::json!({ "ok": "x".repeat(128) }),
            summary: format!("read file {idx}"),
            call_binding: None,
            invocation_surface: None,
        });
    }
    let scope = runtime.begin_mutation().await?.input_evidence_scope();
    runtime.inner.runtime_db.transaction(|tx| {
        let mut canonical = Vec::with_capacity(seeded_tools.len());
        for tool in &seeded_tools {
            crate::runtime_db::evidence::insert_tool_evidence_tx(tx, tool)?;
            canonical.push(
                crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::ToolExecution(
                    tool.clone(),
                ),
            );
        }
        crate::runtime_db::input_evidence_snapshot::register_committed_input_evidence_tx(
            tx, &scope, &canonical,
        )?;
        Ok(())
    })?;
    runtime
        .finish_scheduled_message_processing(
            &scheduled.message,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            std::time::Instant::now(),
            Ok(terminal),
        )
        .await?;
    drop(scheduled);

    // 2. Commit a terminal TaskResult referencing `parent_turn_id`, seed an
    //    unsettled due `TaskResultSettlementRecord`, and enqueue an active
    //    `task_result_recovery` message also referencing `parent_turn_id`.
    let detail = serde_json::json!({
        "rejoin_obligation_id": "heavy-closure-task",
        "rejoin_generation": 1,
        "parent_turn_id": parent_turn_id,
        "terminal_reentry": true,
    });
    let mut result_msg = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "heavy-closure-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "task completed".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    result_msg.turn_id = Some(parent_turn_id.clone());
    result_msg.work_item_id = Some(work.id.clone());
    result_msg.metadata = Some(serde_json::json!({
        "task_id": "heavy-closure-task",
        "task_kind": "command_task",
        "task_status": "completed",
        "task_result_id": result_msg.id,
        "task_detail": detail,
        "work_item_id": work.id,
    }));
    let task = TaskRecord {
        id: "heavy-closure-task".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: harness.now(),
        updated_at: harness.now(),
        parent_message_id: Some(result_msg.id.clone()),
        work_item_id: Some(work.id.clone()),
        summary: None,
        detail: Some(detail),
        recovery: None,
    };
    runtime
        .commit_terminal_task_result(&task, "task_completed", &result_msg)
        .await?;

    let mut queued_recovery = recovery("owner-heavy", "task_result_recovery");
    queued_recovery.turn_id = Some(parent_turn_id.clone());
    queued_recovery.work_item_id = Some(work.id.clone());
    let queued_recovery_id = queued_recovery.id.clone();
    runtime.enqueue(queued_recovery).await?;

    // Advance past the initial settlement recheck deadline so `result_msg` is due.
    harness.advance(std::time::Duration::from_secs(60)).await;

    // 3. Evict the in-memory `VersionedEvidenceCache` and corrupt every
    //    `tool_executions` and `transcript_entries` payload on `parent_turn_id`.
    //    Any transitive closure walk from `Message -> parent_turn -> ToolExecution / Transcript`
    //    would decode those corrupted rows and fail.
    let corrupted_counts: (usize, usize) = runtime.inner.runtime_db.transaction(|tx| {
        let tools = tx.execute(
            "UPDATE tool_executions SET payload_json = '{' WHERE turn_id = ?1",
            [&parent_turn_id],
        )?;
        let transcripts = tx.execute(
            "UPDATE transcript_entries SET payload_json = '{' WHERE turn_id = ?1",
            [&parent_turn_id],
        )?;
        Ok((tools, transcripts))
    })?;
    assert_eq!(corrupted_counts.0, 8);
    assert!(corrupted_counts.1 >= 1);
    runtime
        .inner
        .runtime_db
        .evidence_cache()
        .evict_agent("default");

    // 4. Verify both `prepare_outstanding_recovery_message_id` and
    //    `prepare_task_recovery_read` succeed without touching `ToolExecution`
    //    or `Transcript` rows, while still loading direct `Message`, `Attempt`,
    //    and `WorkExecution` observations accurately.
    let mut mutation = runtime.begin_mutation().await?;
    let found = prepare_outstanding_recovery_message_id(
        runtime,
        &mut mutation,
        Some(&work.id),
        "owner-heavy",
    )
    .await?
    .context("expected outstanding recovery message")?;
    assert_eq!(found.id(), queued_recovery_id);

    let recovery_read = mutation
        .prepare_task_recovery_read(runtime, harness.now())
        .await?
        .context("expected due task recovery read")?;
    assert_eq!(
        recovery_read.source_message(&result_msg.id)?.id,
        result_msg.id
    );
    assert_eq!(
        recovery_read.outstanding(Some(&work.id), "owner-heavy")?,
        Some(queued_recovery_id.as_str())
    );
    assert!(recovery_read.execution_initialized());
    assert!(!recovery_read.execution_lane_busy()?);
    assert!(matches!(
        recovery_read.execution_work_item(&work.id)?,
        ObservedWorkExecution::Present(_)
    ));
    Ok(())
}

#[tokio::test]
async fn task_recovery_inputs_preserve_tombstone_missing_without_tombstone_and_foreign_incarnation_fences(
) -> Result<()> {
    use crate::runtime::{
        resident_input_evidence::ObservedWorkExecution, versioned_domain::ScopeLiveness,
    };
    use crate::runtime_db::{
        cached_scoped_evidence_reader::{CachedScopedEvidenceReader, ScopedEvidenceReadError},
        input_evidence_snapshot::{prune_input_evidence_for_test_tx, InputEvidenceSnapshotError},
    };

    let (_home, runtime) = fixture().await?;
    let msg_a = recovery("owner-a", "task_result_recovery");
    let msg_a_id = msg_a.id.clone();
    runtime.enqueue(msg_a).await?;
    let msg_b = recovery("owner-b", "task_result_recovery");
    let msg_b_id = msg_b.id.clone();
    runtime.enqueue(msg_b).await?;

    let mutation = runtime.begin_mutation().await?;
    let scope = mutation.input_evidence_scope();
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    drop(mutation);

    // 1. Missing non-WorkExecution root without tombstone fails closed (`NeedsPreparation`),
    //    while missing `WorkExecution` root resolves to `ObservedWorkExecution::Absent`.
    runtime.inner.runtime_db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            scope.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            scope_read.facts().control_revision,
        )?;
        let absent_work_roots = BTreeSet::from([
            Key::new(Family::Message, &msg_a_id),
            Key::new(Family::WorkExecution, "never-created-work"),
        ]);
        let loaded =
            reader.load_task_recovery_inputs(&absent_work_roots, true, record_limit, byte_limit)?;
        assert_eq!(loaded.message(&msg_a_id)?.id, msg_a_id);
        assert!(matches!(
            loaded.execution_work_item("never-created-work")?,
            ObservedWorkExecution::Absent
        ));

        let missing_msg_roots =
            BTreeSet::from([Key::new(Family::Message, "missing-without-tombstone")]);
        let err = reader
            .load_task_recovery_inputs(&missing_msg_roots, false, record_limit, byte_limit)
            .expect_err("missing Message without tombstone must fail closed");
        assert!(
            matches!(
                err.downcast_ref::<InputEvidenceSnapshotError>(),
                Some(InputEvidenceSnapshotError::NeedsPreparation { detail, .. })
                    if detail.contains("unavailable without tombstone")
            ),
            "expected unavailable without tombstone error, got: {err:#}"
        );
        Ok(())
    })?;

    // 2. Surviving canonical row paired with an out-of-band tombstone fails closed;
    //    canonical prune + tombstone constructs the cut and marks `source_message` unavailable.
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
               (agent_id, identity_incarnation, family, record_id, prune_revision)
             VALUES (?1, ?2, 'message', ?3, 1)",
            params![scope.agent_id, scope.identity_incarnation, msg_a_id],
        )?;
        Ok(())
    })?;
    let resurrect_err = runtime
        .inner
        .runtime_db
        .read_for_preparation(|tx| {
            let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
            let reader = CachedScopedEvidenceReader::new(
                tx,
                scope.clone(),
                &scope_read,
                ScopeLiveness::ActiveOnly,
                scope_read.facts().control_revision,
            )?;
            let roots = BTreeSet::from([Key::new(Family::Message, &msg_a_id)]);
            reader.load_task_recovery_inputs(&roots, false, record_limit, byte_limit)
        })
        .expect_err("tombstone alongside surviving canonical message must fail closed");
    assert!(
        format!("{resurrect_err:#}")
            .contains("pruned evidence reappeared without committed writer"),
        "unexpected resurrection error: {resurrect_err:#}"
    );

    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            "DELETE FROM input_evidence_prune_tombstones
             WHERE agent_id = ?1 AND identity_incarnation = ?2
               AND family = 'message' AND record_id = ?3",
            params![scope.agent_id, scope.identity_incarnation, msg_a_id],
        )?;
        prune_input_evidence_for_test_tx(tx, &scope, &[Key::new(Family::Message, &msg_a_id)])?;
        tx.execute(
            "INSERT INTO input_evidence_prune_tombstones
               (agent_id, identity_incarnation, family, record_id, prune_revision)
             VALUES (?1, ?2, 'work_execution', 'pruned-work', 2)",
            params![scope.agent_id, scope.identity_incarnation],
        )?;
        Ok(())
    })?;
    runtime.inner.runtime_db.read_for_preparation(|tx| {
        let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
        let reader = CachedScopedEvidenceReader::new(
            tx,
            scope.clone(),
            &scope_read,
            ScopeLiveness::ActiveOnly,
            scope_read.facts().control_revision,
        )?;
        let roots = BTreeSet::from([
            Key::new(Family::Message, &msg_a_id),
            Key::new(Family::WorkExecution, "pruned-work"),
        ]);
        let loaded = reader.load_task_recovery_inputs(&roots, false, record_limit, byte_limit)?;
        assert!(
            loaded.message(&msg_a_id).is_err(),
            "pruned message must be unavailable to source_message"
        );
        assert!(matches!(
            loaded.execution_work_item("pruned-work")?,
            ObservedWorkExecution::Pruned
        ));
        Ok(())
    })?;

    // 3. Foreign `identity_incarnation` row fails closed with `ScopedEvidenceReadError::UnqualifiedRecord`.
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET identity_incarnation = ?1 WHERE message_id = ?2",
            params![scope.identity_incarnation + 1, msg_b_id],
        )?;
        Ok(())
    })?;
    runtime
        .inner
        .runtime_db
        .evidence_cache()
        .evict_agent(&scope.agent_id);
    let foreign_err = runtime
        .inner
        .runtime_db
        .read_for_preparation(|tx| {
            let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
            let reader = CachedScopedEvidenceReader::new(
                tx,
                scope.clone(),
                &scope_read,
                ScopeLiveness::ActiveOnly,
                scope_read.facts().control_revision,
            )?;
            let roots = BTreeSet::from([Key::new(Family::Message, &msg_b_id)]);
            reader.load_task_recovery_inputs(&roots, false, record_limit, byte_limit)
        })
        .expect_err("foreign incarnation Message must fail closed");
    assert!(
        matches!(
            foreign_err.downcast_ref::<ScopedEvidenceReadError>(),
            Some(ScopedEvidenceReadError::UnqualifiedRecord { key, .. })
                if key == &Key::new(Family::Message, &msg_b_id)
        ),
        "expected UnqualifiedRecord, got: {foreign_err:#}"
    );
    Ok(())
}
