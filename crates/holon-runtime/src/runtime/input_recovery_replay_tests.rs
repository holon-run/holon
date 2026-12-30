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
        runtime::resident_input_evidence::{
            InputEvidenceFamily, PreparedInputEvidence as ResidentPreparedEvidence,
        },
        runtime_db::{
            input_mutation_receipts::{
                InputMutationFamily, InputMutationResolution, InputMutationResult,
                PreparedInputMutation, ReceiptlessRecoveryProbe,
            },
            prepared_input_evidence::{
                PreparedExternalInputEvidence, PreparedInputEvidence, PreparedInputRetention,
            },
            retention::RuntimeDbRetentionPolicy,
            transitions::TransitionFaultPoint,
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

    // 1. Audit: real BeforeCommitIndeterminate rollback, BeforeCacheUpdate post-commit
    //    fault, mixed pre-existing + new batch rollback (no CorruptReceipt), and
    //    multi-scope primary_scope routing when secondary sorts before primary.
    let audit_uncommitted =
        AuditEvent::legacy("receiptless_audit_uncommitted", serde_json::json!({"n": 0}));
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommitIndeterminate);
    {
        let mut guard = runtime.begin_mutation().await?;
        assert!(guard
            .append_original_audit_event(audit_uncommitted.clone())
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(runtime
        .storage()
        .read_recent_events(32)?
        .iter()
        .all(|ev| ev.id != audit_uncommitted.id));

    let audit_committed =
        AuditEvent::legacy("receiptless_audit_committed", serde_json::json!({"n": 1}));
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    {
        let mut guard = runtime.begin_mutation().await?;
        assert!(guard
            .append_original_audit_event(audit_committed.clone())
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert!(receiver.try_recv().is_err());
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    let mut recovered_audits = Vec::new();
    while let Ok(ev) = receiver.try_recv() {
        if ev.event.id == audit_committed.id {
            recovered_audits.push(ev.event);
        }
    }
    assert_eq!(recovered_audits.len(), 1);

    // Mixed batch [pre_existing, fresh] rolling back on BeforeCommitIndeterminate must
    // resolve Absent rather than failing closed with CorruptReceipt.
    let audit_fresh_rolled_back =
        AuditEvent::legacy("receiptless_audit_mixed_fresh", serde_json::json!({"n": 2}));
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommitIndeterminate);
    {
        let mut guard = runtime.begin_mutation().await?;
        assert!(guard
            .append_original_audit_events(vec![
                audit_committed.clone(),
                audit_fresh_rolled_back.clone(),
            ])
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(runtime
        .storage()
        .read_recent_events(32)?
        .iter()
        .all(|ev| ev.id != audit_fresh_rolled_back.id));

    // Multi-scope Audit & PlainPosture where lexicographically first scope is secondary.
    let secondary_scope = InputEvidenceScope {
        agent_id: "aaa-secondary".into(),
        identity_incarnation: 1,
    };
    {
        let multi_descriptor = PreparedInputMutation::new(
            InputMutationFamily::Audit,
            "multi-audit-nonce".into(),
            vec![scope.clone(), secondary_scope.clone()],
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
            audit_committed.created_at,
        )?;
        assert_eq!(multi_descriptor.scopes()[0], secondary_scope);
        let attempt = OriginalInputMutationAttempt::new_receiptless(
            multi_descriptor,
            ReceiptlessRecoveryProbe::Audit {
                primary_scope: scope.clone(),
                event_ids: vec![audit_committed.id.clone()],
            },
        );
        let resolution = runtime
            .runtime_db()
            .transaction(|tx| attempt.resolve_in_tx(tx))?;
        let InputMutationResolution::Present(receipt) = resolution else {
            panic!("committed primary-scope audit must resolve Present in multi-scope group");
        };
        assert!(receipt.outcome.scopes[0].audit_events.is_empty());
        assert_eq!(receipt.outcome.scopes[1].scope, scope);
        assert_eq!(receipt.outcome.scopes[1].audit_events.len(), 1);
    }

    // 2. PlainPosture: real BeforeCommitIndeterminate rollback & BeforeCacheUpdate
    //    commit (with committed `agent_state_mutated` audit event republished during
    //    reconcile), plus closed-state probe checks under subsequent/unrelated states.
    let before_state = runtime.agent_state().await?;
    while receiver.try_recv().is_ok() {}
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommitIndeterminate);
    {
        let mut guard = runtime.begin_mutation().await?;
        guard.state.total_model_rounds += 1;
        assert!(guard.persist_state(runtime.storage()).await.is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    assert_eq!(
        runtime.agent_state().await?.total_model_rounds,
        before_state.total_model_rounds
    );
    while let Ok(ev) = receiver.try_recv() {
        assert_ne!(ev.event.kind, "agent_state_mutated");
    }

    let extra_posture_audit =
        AuditEvent::legacy("custom_posture_audit", serde_json::json!({"step": 1}));
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    {
        let mut guard = runtime.begin_mutation().await?;
        guard.state.total_model_rounds += 1;
        assert!(guard
            .persist_state_with_audit(extra_posture_audit.clone())
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert!(receiver.try_recv().is_err());
    runtime.reconcile_posture_observation().await?;
    let committed_posture_state = runtime.agent_state().await?;
    assert_eq!(
        committed_posture_state.total_model_rounds,
        before_state.total_model_rounds + 1
    );
    let mut posture_audits = Vec::new();
    let mut custom_posture_audits = Vec::new();
    while let Ok(ev) = receiver.try_recv() {
        if ev.event.kind == "agent_state_mutated" {
            posture_audits.push(ev.event);
        } else if ev.event.id == extra_posture_audit.id {
            custom_posture_audits.push(ev.event);
        }
    }
    assert_eq!(
        posture_audits.len(),
        1,
        "recovered PlainPosture must republish its committed agent_state_mutated event"
    );
    assert_eq!(
        custom_posture_audits.len(),
        1,
        "recovered PlainPosture must republish its committed extra audit event"
    );

    // Advance state once more so `agent_states` holds a subsequent state S2
    // (`total_model_rounds + 2`), then verify closed PlainPosture probe behavior:
    // - An uncommitted S0 -> S1 attempt (missing audit event) resolves `Absent` (not `Present`)!
    // - The committed S0 -> S1 attempt (present audit event) still resolves `Present` with its audit!
    {
        let mut guard = runtime.begin_mutation().await?;
        guard.state.total_model_rounds += 1;
        guard.persist_state(runtime.storage()).await?;
    }
    {
        let posture_desc = PreparedInputMutation::new(
            InputMutationFamily::AgentPosture,
            "closed-posture-check".into(),
            vec![scope.clone(), secondary_scope],
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
            chrono::Utc::now(),
        )?;
        let uncommitted_under_s2 = OriginalInputMutationAttempt::new_receiptless(
            posture_desc.clone(),
            ReceiptlessRecoveryProbe::PlainPosture {
                primary_scope: scope.clone(),
                expected_before: Some(Box::new(before_state.clone())),
                target_state: Box::new(committed_posture_state.clone()),
                audit_event_ids: vec!["missing-posture-audit".into()],
            },
        );
        let uncommitted_no_audit_under_s2 = OriginalInputMutationAttempt::new_receiptless(
            posture_desc.clone(),
            ReceiptlessRecoveryProbe::PlainPosture {
                primary_scope: scope.clone(),
                expected_before: Some(Box::new(before_state.clone())),
                target_state: Box::new(committed_posture_state.clone()),
                audit_event_ids: Vec::new(),
            },
        );
        let committed_under_s2 = OriginalInputMutationAttempt::new_receiptless(
            posture_desc,
            ReceiptlessRecoveryProbe::PlainPosture {
                primary_scope: scope.clone(),
                expected_before: Some(Box::new(before_state)),
                target_state: Box::new(committed_posture_state),
                audit_event_ids: vec![posture_audits[0].id.clone()],
            },
        );
        runtime.runtime_db().transaction(|tx| {
            assert_eq!(
                uncommitted_under_s2.resolve_in_tx(tx)?,
                InputMutationResolution::Absent
            );
            assert_eq!(
                uncommitted_no_audit_under_s2.resolve_in_tx(tx)?,
                InputMutationResolution::Absent
            );
            let InputMutationResolution::Present(receipt) = committed_under_s2.resolve_in_tx(tx)?
            else {
                panic!("committed posture with durable audit must stay Present after later state writes");
            };
            assert!(receipt.outcome.applied);
            assert!(receipt.outcome.scopes[0].audit_events.is_empty());
            assert_eq!(receipt.outcome.scopes[1].audit_events.len(), 1);
            Ok(())
        })?;
    }

    // 3. Receiptless ACP Transcript (initial insert + streaming ID-reuse update):
    //    real BeforeCommitIndeterminate rollback & post-commit ToolResultCommitAckLost,
    //    verifying resident InputEvidence contents after reconciliation.
    let mut acp_entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        None,
        None,
        serde_json::json!({
            "driver": "acp",
            "turn_id": "turn-acp-probe",
            "blocks": [{"type": "text", "text": "chunk 1"}],
        }),
    );
    acp_entry.stop_reason = None;

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::transcript(
            scope.clone(),
            "acp-transcript-rollback-1".into(),
            acp_entry.created_at,
            acp_entry.clone(),
        )?
        .with_fault_for_test(TransitionFaultPoint::BeforeCommitIndeterminate);
        assert!(mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after transcript rollback")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        assert!(mutation
            .capture_scoped_input_roots_read(
                "test.acp_transcript_rollback",
                std::collections::BTreeSet::from([
                    crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                        InputEvidenceFamily::Transcript,
                        &acp_entry.id,
                    ),
                ]),
                Default::default(),
                false,
                None,
                None,
            )
            .is_err());
    }

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::transcript(
            scope.clone(),
            "acp-transcript-commit-1".into(),
            acp_entry.created_at,
            acp_entry.clone(),
        )?;
        assert!(mutation
            .commit_prepared_evidence(
                prepared,
                Some(TransitionFaultPoint::ToolResultCommitAckLost),
            )
            .await
            .is_err());
    }
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after transcript commit recovery")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_transcript_commit",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::Transcript,
                    &acp_entry.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::Transcript, &acp_entry.id)?
            .context("recovered transcript must be qualified in SQLite")?;
        let ResidentPreparedEvidence::Transcript(installed) = &qualified.record else {
            panic!("expected qualified Transcript record");
        };
        assert_eq!(
            installed.data["blocks"],
            serde_json::json!([{"type": "text", "text": "chunk 1"}])
        );
        assert_eq!(installed.stop_reason, None);
    }

    // ACP streaming update reusing the SAME `acp_entry.id`:
    // - Rolled-back update over existing "chunk 1" row must resolve Absent (keep "chunk 1").
    // - Committed update with lost ACK must resolve Present (install "chunk 1 + chunk 2").
    let mut acp_entry_updated = acp_entry.clone();
    acp_entry_updated.data["blocks"] =
        serde_json::json!([{"type": "text", "text": "chunk 1 + chunk 2"}]);
    acp_entry_updated.stop_reason = Some("end_turn".into());

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::transcript(
            scope.clone(),
            "acp-transcript-update-rollback".into(),
            acp_entry_updated.created_at,
            acp_entry_updated.clone(),
        )?
        .with_fault_for_test(TransitionFaultPoint::BeforeCommitIndeterminate);
        assert!(mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after rolled-back ACP transcript update")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_transcript_update_rollback",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::Transcript,
                    &acp_entry.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::Transcript, &acp_entry.id)?
            .context("existing transcript must remain qualified")?;
        let ResidentPreparedEvidence::Transcript(installed) = &qualified.record else {
            panic!("expected qualified Transcript record");
        };
        assert_eq!(
            installed.data["blocks"],
            serde_json::json!([{"type": "text", "text": "chunk 1"}]),
            "rolled-back ACP transcript update must not overwrite resident chunk 1"
        );
        assert_eq!(installed.stop_reason, None);
    }

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::transcript(
            scope.clone(),
            "acp-transcript-update-commit".into(),
            acp_entry_updated.created_at,
            acp_entry_updated.clone(),
        )?;
        assert!(mutation
            .commit_prepared_evidence(
                prepared,
                Some(TransitionFaultPoint::ToolResultCommitAckLost),
            )
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after committed ACP transcript update")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_transcript_update_commit",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::Transcript,
                    &acp_entry.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::Transcript, &acp_entry.id)?
            .context("updated transcript must be qualified")?;
        let ResidentPreparedEvidence::Transcript(installed) = &qualified.record else {
            panic!("expected qualified Transcript record");
        };
        assert_eq!(
            installed.data["blocks"],
            serde_json::json!([{"type": "text", "text": "chunk 1 + chunk 2"}])
        );
        assert_eq!(installed.stop_reason.as_deref(), Some("end_turn"));
    }

    // 4. Receiptless ACP Deferred Tool (`status: Deferred`, `call_binding: None`)
    //    and subsequent ACP ToolCallUpdate reusing the SAME `tool.id` (`Deferred` -> `Success`):
    let deferred_tool = ToolExecutionRecord {
        id: "tool:acp-deferred-and-updated".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "Read".into(),
        created_at: acp_entry.created_at,
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::ExternalEvidence,
        status: ToolExecutionStatus::Deferred,
        input: serde_json::json!({"path": "README.md"}),
        output: serde_json::Value::Null,
        summary: "reading README.md".into(),
        call_binding: None,
        invocation_surface: Some("acp".into()),
    };

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::tool(
            scope.clone(),
            "acp-deferred-tool-rollback".into(),
            deferred_tool.created_at,
            deferred_tool.clone(),
            Vec::new(),
        )?
        .with_fault_for_test(TransitionFaultPoint::BeforeCommitIndeterminate);
        assert!(!prepared.persists_receipt());
        assert!(mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after deferred tool rollback")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        assert!(mutation
            .capture_scoped_input_roots_read(
                "test.acp_deferred_tool_rollback",
                std::collections::BTreeSet::from([
                    crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                        InputEvidenceFamily::ToolExecution,
                        &deferred_tool.id,
                    ),
                ]),
                Default::default(),
                false,
                None,
                None,
            )
            .is_err());
    }

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::tool(
            scope.clone(),
            "acp-deferred-tool-commit".into(),
            deferred_tool.created_at,
            deferred_tool.clone(),
            Vec::new(),
        )?;
        assert!(mutation
            .commit_prepared_evidence(
                prepared,
                Some(TransitionFaultPoint::ToolResultCommitAckLost),
            )
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after committed deferred tool recovery")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_deferred_tool_commit",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::ToolExecution,
                    &deferred_tool.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::ToolExecution, &deferred_tool.id)?
            .context("committed Deferred ACP tool must be qualified")?;
        let ResidentPreparedEvidence::ToolExecution(installed) = &qualified.record else {
            panic!("expected ToolExecution projection");
        };
        assert_eq!(installed.status, ToolExecutionStatus::Deferred);
    }

    let mut settled_tool = deferred_tool.clone();
    settled_tool.status = ToolExecutionStatus::Success;
    settled_tool.completed_at = Some(acp_entry.created_at);
    settled_tool.duration_ms = 5;
    settled_tool.output = serde_json::json!({"ok": true});
    settled_tool.summary = "read README.md".into();

    // Rolled-back update reusing `deferred_tool.id` must NOT match the existing Deferred row.
    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::tool(
            scope.clone(),
            "acp-settled-tool-rollback".into(),
            settled_tool.created_at,
            settled_tool.clone(),
            Vec::new(),
        )?
        .with_fault_for_test(TransitionFaultPoint::BeforeCommitIndeterminate);
        assert!(mutation
            .commit_prepared_evidence(prepared, None)
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after rolled-back ACP tool update")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_settled_tool_rollback",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::ToolExecution,
                    &deferred_tool.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::ToolExecution, &deferred_tool.id)?
            .context("prior Deferred tool must remain qualified")?;
        let ResidentPreparedEvidence::ToolExecution(installed) = &qualified.record else {
            panic!("expected ToolExecution projection");
        };
        assert_eq!(
            installed.status,
            ToolExecutionStatus::Deferred,
            "rolled-back ACP tool update must not falsely report Present"
        );
    }

    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::tool(
            scope.clone(),
            "acp-settled-tool-commit".into(),
            settled_tool.created_at,
            settled_tool.clone(),
            Vec::new(),
        )?;
        assert!(mutation
            .commit_prepared_evidence(
                prepared,
                Some(TransitionFaultPoint::ToolResultCommitAckLost),
            )
            .await
            .is_err());
    }
    runtime.reconcile_posture_observation().await?;
    {
        let snap = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("snapshot after committed ACP tool update")?;
        assert!(snap.scheduler_observer.is_some());
        let mutation = runtime.begin_mutation().await?;
        let captured = mutation.capture_scoped_input_roots_read(
            "test.acp_settled_tool_commit",
            std::collections::BTreeSet::from([
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    InputEvidenceFamily::ToolExecution,
                    &deferred_tool.id,
                ),
            ]),
            Default::default(),
            false,
            None,
            None,
        )?;
        let qualified = captured
            .lookup_borrowed(InputEvidenceFamily::ToolExecution, &deferred_tool.id)?
            .context("settled ACP tool must be qualified")?;
        let ResidentPreparedEvidence::ToolExecution(installed) = &qualified.record else {
            panic!("expected ToolExecution projection");
        };
        assert_eq!(installed.status, ToolExecutionStatus::Success);
    }

    // All receiptless operations above wrote 0 rows to `input_mutation_receipts`.
    let receipt_rows: i64 = runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM input_mutation_receipts",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(receipt_rows, 0);

    // 5. Retention persists a receipt so uncommitted vs committed indeterminate
    //    attempts resolve from canonical receipt storage with an exact report.
    let expired_at = chrono::Utc::now() - chrono::Duration::days(400);
    let mut expired_tool = settled_tool.clone();
    expired_tool.id = "tool:expired-for-retention".into();
    expired_tool.created_at = expired_at;
    expired_tool.completed_at = Some(expired_at);
    {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = PreparedInputEvidence::tool(
            scope.clone(),
            "seed-expired-tool".into(),
            expired_at,
            expired_tool,
            Vec::new(),
        )?;
        mutation.commit_prepared_evidence(prepared, None).await?;
    }
    let now = chrono::Utc::now();
    let policy = RuntimeDbRetentionPolicy {
        enabled: true,
        tool_executions_days: 1,
        tool_executions_min_rows: 1,
        ..Default::default()
    };
    let retention_command = PreparedExternalInputEvidence::Retention(PreparedInputRetention::new(
        vec![scope],
        "retention-exact-receipt".into(),
        now,
        policy,
        now,
    )?);
    let retention_attempt = retention_command.recovery_attempt();
    assert_eq!(
        runtime
            .runtime_db()
            .transaction(|tx| retention_attempt.resolve_in_tx(tx))?,
        InputMutationResolution::Absent,
        "uncommitted Retention must resolve Absent, never unconditionally Present"
    );
    runtime
        .runtime_db()
        .commit_prepared_external_input_evidence(&retention_command)?;
    let InputMutationResolution::Present(retention_receipt) = runtime
        .runtime_db()
        .transaction(|tx| retention_attempt.resolve_in_tx(tx))?
    else {
        panic!("committed Retention must resolve Present from its persisted receipt");
    };
    let InputMutationResult::Retention { report } = retention_receipt.outcome.result else {
        panic!("expected Retention result");
    };
    assert_eq!(report.tool_executions.deleted_rows, 1);

    let _next_mutation = runtime.begin_mutation().await?;
    Ok(())
}
