use super::*;
use crate::{
    runtime::{
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
        tests::support::{context_config, tempdir, StubProvider},
    },
    types::{
        AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority, ToolExecutionRecord,
        ToolExecutionStatus, TurnNoBriefReason, TurnTerminalKind, TurnTerminalRecord,
    },
};

async fn started() -> Result<(RuntimeHandle, tempfile::TempDir, TurnTerminalRecord)> {
    let home = tempdir()?;
    let runtime = RuntimeHandle::new(
        "terminal-inputs",
        home.path().to_path_buf(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "terminal-inputs".into(),
        context_config(),
    )?;
    runtime
        .enqueue(MessageEnvelope::new(
            "terminal-inputs",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "qualified terminal".into(),
            },
        ))
        .await?;
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("source was not claimed")
    };
    runtime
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
    let state = runtime.agent_state().await?;
    let terminal = TurnTerminalRecord {
        turn_id: state
            .current_turn_id
            .clone()
            .context("started Turn missing")?,
        turn_index: state.turn_index,
        kind: TurnTerminalKind::Completed,
        reason: None,
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: runtime.now(),
        duration_ms: 1,
    };
    Ok((runtime, home, terminal))
}

fn tool(terminal: &TurnTerminalRecord, index: usize) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: format!("terminal-tool-{index:03}"),
        agent_id: "terminal-inputs".into(),
        work_item_id: None,
        turn_id: Some(terminal.turn_id.clone()),
        turn_index: terminal.turn_index,
        tool_name: "GenerateImage".into(),
        created_at: terminal.completed_at,
        completed_at: Some(terminal.completed_at),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({}),
        output: serde_json::json!({"artifact": "x".repeat(8192)}),
        summary: "generated attachment".into(),
        call_binding: None,
        invocation_surface: None,
    }
}

#[tokio::test]
async fn qualified_terminal_full_members_are_sql_free_and_held_through_last_clone() -> Result<()> {
    let (runtime, _home, terminal) = started().await?;
    for index in 0..70 {
        runtime
            .persist_tool_execution_evidence(&tool(&terminal, index))
            .await?;
    }
    let before = runtime.inner.mutation_owner.capture()?.unwrap();
    let read = runtime.prepare_turn_record_read(&terminal.turn_id).await?;
    let after = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(before.token, after.token);
    assert!(Arc::ptr_eq(
        before.scheduler_observer.as_ref().unwrap(),
        after.scheduler_observer.as_ref().unwrap(),
    ));
    match (&before.current, &after.current) {
        (Some(before), Some(after)) => assert!(Arc::ptr_eq(before, after)),
        (None, None) => {}
        _ => panic!("terminal read changed Current"),
    }
    drop((before, after));
    assert_eq!(read.members.tools.len(), 70);
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let old_root = Arc::downgrade(&root);
    drop(root);
    runtime
        .append_original_audit_event(crate::types::AuditEvent::legacy(
            "terminal-cut-test",
            serde_json::json!({}),
        ))
        .await?;
    assert!(old_root.upgrade().is_none());
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE messages RENAME TO terminal_forbidden_messages;
             ALTER TABLE briefs RENAME TO terminal_forbidden_briefs;
             ALTER TABLE tool_executions RENAME TO terminal_forbidden_tools;
             ALTER TABLE turn_records RENAME TO terminal_forbidden_turns;
             ALTER TABLE wait_conditions RENAME TO terminal_forbidden_waits;",
        )?;
        Ok(())
    })?;
    let record = RuntimeHandle::build_turn_record_from_inputs(read, &terminal)?;
    assert_eq!(
        record.tool_execution_ids,
        (0..70)
            .map(|index| format!("terminal-tool-{index:03}"))
            .collect::<Vec<_>>()
    );
    let source = Arc::downgrade(record._source.as_ref().unwrap());
    let last = record.try_clone()?;
    drop(record);
    assert!(source.upgrade().is_some());
    assert_eq!(last.tool_execution_ids.len(), 70);
    drop(last);
    assert!(source.upgrade().is_none());
    Ok(())
}

#[tokio::test]
async fn qualified_terminal_refuses_raw_and_changed_members_without_partial_publication(
) -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError;
    let (runtime, _home, terminal) = started().await?;
    let raw = tool(&terminal, 0);
    runtime.storage().append_tool_execution(&raw)?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let token = root.token;
    drop(root);
    let error = runtime
        .prepare_turn_record_read(&terminal.turn_id)
        .await
        .err()
        .context("raw Tool was accepted")?;
    assert!(matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::NeedsPreparation { .. })
    ));
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        token
    );
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM tool_executions WHERE evidence_id=?1",
            [&raw.id],
        )?;
        Ok(())
    })?;
    runtime.persist_tool_execution_evidence(&raw).await?;
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "UPDATE tool_executions SET payload_json=json_set(payload_json,'$.summary','changed outside writer')
             WHERE evidence_id=?1", [&raw.id],
        )?;
        Ok(())
    })?;
    let refreshed = runtime.prepare_turn_record_read(&terminal.turn_id).await?;
    assert!(refreshed.members.tools.contains(&raw.id));
    Ok(())
}

/// #5044 contract test at the WaitFor registration read boundary: after a
/// committed concurrent work delta drops the published resident, the
/// registration read must recover with exactly one bounded re-preparation of
/// the same named request. capture_work_read reads the live published root,
/// so committing the invalidating delta before the call is observationally
/// identical to landing it between begin_mutation and the read, and keeps the
/// test deterministic. Pre-fix (no boundary retry) this call fails with
/// WorkReadError::IncompleteLive.
#[tokio::test]
async fn turn_record_read_boundary_republishes_after_committed_delta_drop() -> Result<()> {
    use crate::runtime::resident_work::WorkCaptureRequest;
    use crate::runtime::state_mutation::work_read_incomplete;
    use std::collections::BTreeMap;

    let (runtime, _home, terminal) = started().await?;

    // Establish the published Work resident and take its committed revision.
    let mut mutation = runtime.begin_mutation().await?;
    mutation
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await?;
    let resident = mutation
        .capture_published_root()?
        .work
        .clone()
        .expect("published Work resident");
    let sql_revision = resident.coverage().revision;
    let mut concurrent_coverage = resident.coverage().clone();
    concurrent_coverage.revision = sql_revision + 1;
    let scope = mutation.input_evidence_scope();
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 17;
    let event =
        crate::types::AuditEvent::legacy("registration_boundary_delta_drop", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |delta_scope| {
            let mut committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(delta_scope)
                .commit_agent_posture(&command)?;
            committed.effects.work_delta =
                Some(crate::runtime::resident_work::CommittedWorkDelta {
                    scope: delta_scope.clone(),
                    base_revision: sql_revision + 1,
                    revision: sql_revision + 1,
                    records: Vec::new(),
                    removals: BTreeMap::new(),
                    coverage: concurrent_coverage,
                });
            committed.effects.work_delta_requires_prepared_domain = true;
            Ok(committed)
        })
        .await?;
    let error = mutation
        .capture_work(&WorkCaptureRequest::current())
        .expect_err("the committed delta drop must leave an unprepared projection");
    assert!(
        work_read_incomplete(&error),
        "the registration read boundary must observe IncompleteLive, got {error:#}"
    );
    drop(mutation);

    // The registration read boundary recovers with one bounded re-preparation.
    let inputs = runtime.prepare_turn_record_read(&terminal.turn_id).await?;
    assert_eq!(inputs.work.work.scope, scope);
    assert_eq!(
        inputs.work.work.revision,
        sql_revision + 1,
        "the re-preparation must republish at the committed revision"
    );
    Ok(())
}

#[tokio::test]
async fn finite_terminal_read_treats_deleted_turn_as_absent_member() -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        optional_turn_present_tx, InputEvidenceSnapshotError,
    };

    let (runtime, _home, terminal) = started().await?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let token = root.token;
    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: "terminal-inputs".into(),
        identity_incarnation: root.token.identity_incarnation,
    };
    drop(root);

    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM turn_records WHERE turn_id=?1",
            [&terminal.turn_id],
        )?;
        assert!(
            !optional_turn_present_tx(tx, &scope, &terminal.turn_id)?,
            "optional turn selection observes canonical Turn absence directly"
        );
        Ok(())
    })?;
    let error = runtime
        .prepare_turn_record_read(&terminal.turn_id)
        .await
        .err()
        .context("dangling started Attempt Turn deletion was accepted")?;
    assert!(matches!(
        error.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::UnprovableAttemptTurn(_))
    ));
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        token
    );
    Ok(())
}

#[tokio::test]
async fn retired_destructive_fence_rewrite_reads_canonical_turn() -> Result<()> {
    let (runtime, _home, terminal) = started().await?;
    let turn_id = terminal.turn_id.clone();

    // Settle the started dispatch so a later queued input may deliver.
    runtime
        .persist_turn_terminal_record(
            TurnTerminalKind::Completed,
            None,
            Some(TurnNoBriefReason::ToolOnlyWait),
            1,
            None,
            true,
        )
        .await?;

    // A settled Turn is no longer prepared by the active binding. Request
    // its Wait relation explicitly before exercising the canonical read.
    {
        let mut request = WorkCaptureRequest::current();
        request.include_live = false;
        request.nonopen_limit = 0;
        request.required_turn_ids.insert(turn_id.clone());
        let mut mutation = runtime.begin_mutation().await?;
        mutation.prepare_owner_work_request(&request).await?;
    }
    // Sanity: the completed Turn reads cleanly before any drift.
    runtime.prepare_turn_record_read(&turn_id).await?;

    // v117-era state: the payload still carries the retired fence key.
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "UPDATE turn_records
             SET payload_json = json_set(
               payload_json, '$.destructive_operation_id', 'legacy-fence')
             WHERE turn_id = ?1",
            [&turn_id],
        )?;
        Ok(())
    })?;
    runtime.prepare_turn_record_read(&turn_id).await?;

    // Replay the v121 fence retirement rewrite.
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "UPDATE turn_records
             SET payload_json = CASE
               WHEN terminal_kind IS NULL THEN json_remove(
                 json_set(payload_json, '$.external_side_effect_possible', json('true')),
                 '$.destructive_operation_id')
               ELSE json_remove(payload_json, '$.destructive_operation_id')
             END
             WHERE json_extract(payload_json, '$.destructive_operation_id') IS NOT NULL;",
        )?;
        Ok(())
    })?;

    // Turn input preparation trusts canonical turn_records directly with no
    // shadow fingerprint table required.
    let pre_repair = runtime.prepare_turn_record_read(&turn_id).await?;
    assert!(pre_repair.members.turns.contains(&turn_id));

    Ok(())
}
