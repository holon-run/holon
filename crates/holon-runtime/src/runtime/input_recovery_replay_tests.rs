use super::*;
use crate::{
    runtime::{
        mutation_owner::{MutationOwner, MutationOwnerError},
        mutation_witness::MutationWitness,
        resident_input_evidence::InputEvidenceScope,
        tests::support::{context_config, StubProvider},
        RuntimeHandle,
    },
    runtime_db::{
        input_mutation_receipts::OriginalInputMutationAttempt,
        prepared_input_evidence::InputEvidenceWrite, transitions::InputMutationExecution,
    },
    types::{brief_created_event_for, BriefKind, BriefRecord},
};

fn runtime_fixture() -> Result<(tempfile::TempDir, tempfile::TempDir, RuntimeHandle)> {
    let home = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )?;
    runtime
        .storage()
        .enable_event_bus(crate::storage::EventBus::new(32))?;
    Ok((home, workspace, runtime))
}

#[tokio::test]
async fn successful_brief_replay_returns_original_result_without_republishing_event() -> Result<()>
{
    let (_home, _workspace, runtime) = runtime_fixture()?;
    let mut receiver = runtime
        .storage()
        .subscribe_events()?
        .context("fixture event receiver")?;
    let brief = BriefRecord::new("default", BriefKind::Ack, "original brief", None, None);
    runtime.persist_brief(&brief).await?;
    let mut first = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if event.event.kind == "brief_created" {
            first.push(event.event);
        }
    }
    assert_eq!(first.len(), 1);
    let before = runtime
        .storage()
        .read_brief_by_id(&brief.id)?
        .context("original Brief")?;
    runtime.persist_brief(&brief).await?;
    assert_eq!(
        runtime.storage().read_brief_by_id(&brief.id)?,
        Some(before.clone())
    );
    assert_eq!(
        runtime.agent_state().await?.last_brief_at,
        Some(before.created_at)
    );
    while let Ok(event) = receiver.try_recv() {
        assert_ne!(
            event.event.kind, "brief_created",
            "observed replay cannot resend old audit"
        );
    }
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(32)?
            .iter()
            .filter(|event| event.kind == "brief_created")
            .count(),
        1
    );
    assert_eq!(
        runtime.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM input_mutation_receipts WHERE command_nonce=?1",
            [&first[0].id],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    Ok(())
}

#[tokio::test]
async fn real_lost_ack_without_observed_replay_still_publishes_original_brief_event() -> Result<()>
{
    let (_home, _workspace, runtime) = runtime_fixture()?;
    let mut receiver = runtime
        .storage()
        .subscribe_events()?
        .context("fixture event receiver")?;
    let brief = BriefRecord::new("default", BriefKind::Ack, "lost ACK Brief", None, None);
    let event = brief_created_event_for(&brief)?;
    let scope = InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.instance_incarnation(),
    };
    let prepared = runtime.storage().prepare_input_evidence(
        scope,
        event.id.clone(),
        brief.created_at,
        InputEvidenceWrite::BriefCreated {
            brief: brief.clone(),
            event: event.clone(),
        },
    )?;
    let witness = MutationWitness::input_mutation(
        event.id.clone(),
        OriginalInputMutationAttempt::new(prepared.descriptor().clone()),
    )?;
    {
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            event.id.clone(),
            witness.clone(),
        )?;
        assert!(matches!(
            runtime
                .storage()
                .commit_prepared_input_evidence(&prepared)?,
            InputMutationExecution::Committed { .. }
        ));
        // Real SQL committed, but the original ACK never became Known facts.
        // There is deliberately no typed Replayed observation on this attempt.
        witness.finish_original_attempt();
    }
    assert!(!witness.input_storage_replayed());
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert!(receiver.try_recv().is_err());
    runtime.reconcile_posture_observation().await?;
    let mut published = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if event.event.kind == "brief_created" {
            published.push(event.event);
        }
    }
    let stored = runtime
        .storage()
        .read_recent_events(32)?
        .into_iter()
        .filter(|stored| stored.id == event.id)
        .collect::<Vec<_>>();
    assert_eq!(stored.len(), 1);
    assert_eq!(published, stored);
    runtime.reconcile_posture_observation().await?;
    while let Ok(event) = receiver.try_recv() {
        assert_ne!(
            event.event.kind, "brief_created",
            "completed restoration cannot resend"
        );
    }
    assert_eq!(
        runtime
            .storage()
            .read_brief_by_id(&brief.id)?
            .unwrap()
            .created_event_seq,
        Some(stored[0].event_seq)
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    Ok(())
}

#[tokio::test]
async fn receiptless_mutations_recover_lost_ack_and_uncommitted_indeterminate_attempts(
) -> Result<()> {
    use crate::{
        runtime_db::transitions::{
            AgentPostureTransitionCommand, AgentStateMutation, PreparedInputTransition,
        },
        types::{
            AuditEvent, AuthorityClass, ToolExecutionRecord, ToolExecutionStatus, TranscriptEntry,
            TranscriptEntryKind,
        },
    };

    let (_home, _workspace, runtime) = runtime_fixture()?;
    let mut receiver = runtime
        .storage()
        .subscribe_events()?
        .context("fixture event receiver")?;
    let scope = InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.instance_incarnation(),
    };

    // 1. Ordinary Audit: simulate indeterminate/lost ACK both when SQL did NOT
    //    commit and when SQL DID commit, without writing `input_mutation_receipts`.
    let audit_uncommitted =
        AuditEvent::legacy("receiptless_audit_uncommitted", serde_json::json!({"n": 0}));
    let prepared_uncommitted = PreparedInputTransition::audit(
        scope.clone(),
        audit_uncommitted.id.clone(),
        audit_uncommitted.created_at,
        audit_uncommitted.clone(),
        None,
    )?;
    assert!(!prepared_uncommitted.persists_receipt());
    {
        let witness = MutationWitness::input_mutation(
            audit_uncommitted.id.clone(),
            prepared_uncommitted.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            audit_uncommitted.id.clone(),
            witness.clone(),
        )?;
        // Indeterminate outcome where SQL rolled back before committing.
        witness.finish_original_attempt();
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());

    let audit_committed =
        AuditEvent::legacy("receiptless_audit_committed", serde_json::json!({"n": 1}));
    let prepared_audit = PreparedInputTransition::audit(
        scope.clone(),
        audit_committed.id.clone(),
        audit_committed.created_at,
        audit_committed.clone(),
        None,
    )?;
    {
        let witness = MutationWitness::input_mutation(
            audit_committed.id.clone(),
            prepared_audit.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            audit_committed.id.clone(),
            witness.clone(),
        )?;
        let limits = runtime.inner.input_evidence_budget.limits();
        let record_limit = usize::try_from(limits.record_limit)?;
        let byte_limit =
            usize::try_from(limits.history_per_agent_bytes + limits.pending_per_agent_bytes)?;
        assert!(matches!(
            runtime
                .runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition_with_work_request_and_memory_budget(
                    &prepared_audit,
                    &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                        capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                        record_limit,
                        byte_limit,
                    },
                    &runtime.inner.input_evidence_budget,
                    &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                        recovery_at: None,
                        query: Default::default(),
                        capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                        record_limit,
                        byte_limit,
                    },
                )?,
            InputMutationExecution::Committed { .. }
        ));
        witness.finish_original_attempt();
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    let mut recovered_audits = Vec::new();
    while let Ok(ev) = receiver.try_recv() {
        if ev.event.kind == "receiptless_audit_committed" {
            recovered_audits.push(ev.event);
        }
    }
    assert_eq!(recovered_audits.len(), 1);

    // 2. Plain posture: test both rolled-back and committed indeterminate attempts.
    let before_state = runtime.agent_state().await?;
    let mut target_state = before_state.clone();
    target_state.total_model_rounds += 1;
    let posture_uncommitted = PreparedInputTransition::plain_posture(
        scope.clone(),
        "plain-posture-uncommitted".into(),
        chrono::Utc::now(),
        AgentPostureTransitionCommand {
            agent_id: "default".into(),
            expected_incarnation: Some(scope.identity_incarnation),
            agent_state: AgentStateMutation {
                expected: Some(Box::new(before_state.clone())),
                record: Box::new(target_state.clone()),
            },
            audit_events: Vec::new(),
            fault: None,
        },
    )?;
    {
        let witness = MutationWitness::input_mutation(
            "plain-posture-uncommitted".into(),
            posture_uncommitted.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            "plain-posture-uncommitted".into(),
            witness.clone(),
        )?;
        witness.finish_original_attempt();
    }
    runtime.reconcile_posture_observation().await?;
    assert_eq!(
        runtime.agent_state().await?.total_model_rounds,
        before_state.total_model_rounds
    );

    let posture_committed = PreparedInputTransition::plain_posture(
        scope.clone(),
        "plain-posture-committed".into(),
        chrono::Utc::now(),
        AgentPostureTransitionCommand {
            agent_id: "default".into(),
            expected_incarnation: Some(scope.identity_incarnation),
            agent_state: AgentStateMutation {
                expected: Some(Box::new(before_state.clone())),
                record: Box::new(target_state.clone()),
            },
            audit_events: Vec::new(),
            fault: None,
        },
    )?;
    {
        let witness = MutationWitness::input_mutation(
            "plain-posture-committed".into(),
            posture_committed.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            "plain-posture-committed".into(),
            witness.clone(),
        )?;
        let limits = runtime.inner.input_evidence_budget.limits();
        let record_limit = usize::try_from(limits.record_limit)?;
        let byte_limit =
            usize::try_from(limits.history_per_agent_bytes + limits.pending_per_agent_bytes)?;
        runtime
            .runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition_with_work_request_and_memory_budget(
                &posture_committed,
                &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                    capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                    record_limit,
                    byte_limit,
                },
                &runtime.inner.input_evidence_budget,
                &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                    recovery_at: None,
                    query: Default::default(),
                    capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                    record_limit,
                    byte_limit,
                },
            )?;
        witness.finish_original_attempt();
    }
    runtime.reconcile_posture_observation().await?;
    assert_eq!(
        runtime.agent_state().await?.total_model_rounds,
        target_state.total_model_rounds
    );

    // 3. Receiptless Transcript and completed internal Tool: lost ACK recovers
    //    cleanly and leaves `MutationOwner` usable for subsequent mutations.
    let entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "lost ack transcript"}),
    );
    let prepared_transcript = runtime.storage().prepare_input_evidence(
        scope.clone(),
        format!("transcript:{}", entry.id),
        entry.created_at,
        InputEvidenceWrite::Transcript(entry.clone()),
    )?;
    {
        let witness = MutationWitness::input_mutation(
            prepared_transcript.descriptor().command_nonce().to_owned(),
            prepared_transcript.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            prepared_transcript.descriptor().command_nonce().to_owned(),
            witness.clone(),
        )?;
        runtime
            .storage()
            .commit_prepared_input_evidence(&prepared_transcript)?;
        witness.finish_original_attempt();
    }
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());

    let tool = ToolExecutionRecord {
        id: "tool:lost-ack-internal".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "Read".into(),
        created_at: entry.created_at,
        completed_at: Some(entry.created_at),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({"path": "README.md"}),
        output: serde_json::json!({"ok": true}),
        summary: "read".into(),
        call_binding: None,
        invocation_surface: None,
    };
    let prepared_tool = runtime.storage().prepare_input_evidence(
        scope,
        "tool:lost-ack-internal".into(),
        tool.created_at,
        InputEvidenceWrite::Tool(tool),
    )?;
    {
        let witness = MutationWitness::input_mutation(
            prepared_tool.descriptor().command_nonce().to_owned(),
            prepared_tool.recovery_attempt(),
        )?;
        let mut permits =
            MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut permits,
            prepared_tool.descriptor().command_nonce().to_owned(),
            witness.clone(),
        )?;
        runtime
            .storage()
            .commit_prepared_input_evidence(&prepared_tool)?;
        witness.finish_original_attempt();
    }
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());

    // Subsequent normal mutation must reserve and commit without `NeedsReconcile`.
    let _next_mutation = runtime.begin_mutation().await?;

    let receipt_rows: i64 = runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM input_mutation_receipts",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(receipt_rows, 0);
    Ok(())
}
