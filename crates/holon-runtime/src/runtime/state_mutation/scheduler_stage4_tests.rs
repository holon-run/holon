use std::sync::Arc;

use anyhow::{Context, Result};

use super::*;
use crate::{
    runtime::{
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputWindowSelector,
        },
        resident_scheduling::SchedulingCaptureRequest,
        scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor},
        tests::support::{context_config, isolate_test_user_home, tempdir, StubProvider},
    },
    runtime_db::{
        cached_scoped_evidence_reader::ScopedEvidenceReadError,
        input_evidence_snapshot::{
            register_committed_input_evidence_tx, CanonicalInputEvidence, InputEvidenceLoadRequest,
            InputWindowRequest,
        },
        prepared_input_evidence::PreparedInputEvidence as PreparedDbWrite,
        repositories::upsert_turn_record_tx,
    },
    types::{
        AuditEvent, AuthorityClass, BriefKind, BriefRecord, MessageBody, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, QueueEntryStatus, TaskStatus, TurnRecord,
    },
};

fn stage4_fixture() -> (tempfile::TempDir, RuntimeHandle) {
    let home = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "scheduler-stage4",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("stage4-reply")),
        "scheduler-stage4".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    (home, runtime)
}

#[tokio::test]
async fn prepare_scheduler_read_and_scheduling_only_preserve_context_publication_across_queue_appends_and_cache_eviction(
) -> Result<()> {
    let (_home, runtime) = stage4_fixture();
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;

    let (scope, brief_id) = {
        let mut mutation = runtime.begin_mutation().await?;
        let scope = mutation.input_evidence_scope();
        let brief = BriefRecord::new(
            &scope.agent_id,
            BriefKind::Result,
            "stage4-scheduler-brief",
            None,
            None,
        );
        let brief_id = brief.id.clone();
        mutation
            .commit_prepared_evidence(
                PreparedDbWrite::brief_created(
                    scope.clone(),
                    crate::ids::audit_event_id(),
                    brief.created_at,
                    brief,
                    AuditEvent::legacy("brief_created", serde_json::json!({"brief_id": brief_id})),
                    Vec::new(),
                )?,
                None,
            )
            .await?;
        (scope, brief_id)
    };

    // Seed 6 historical turns and publish a full context-window `input_evidence`
    // cut on `AgentSnapshot` under a fresh owner reservation.
    runtime.inner.runtime_db.transaction(|tx| {
        for index in 1..=6 {
            let turn = TurnRecord::new(&scope.agent_id, format!("stage4-ctx-turn-{index}"), index);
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
    // Clear the pre-raw-insert resident baseline so `prepare_owner_input_request`
    // loads the 6 newly seeded historical turns from SQLite.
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

    let turn6_key = Key::new(Family::Turn, "stage4-ctx-turn-6");
    assert!(mutation
        .capture_input_evidence()?
        .lookup(&turn6_key)?
        .is_some());
    drop(mutation);

    // Enqueue an external webhook message through the real ingress path: this
    // advances `input_evidence_revisions` / `birth_cursor` and `owner_epoch`.
    // Before Stage 4, the next `prepare_scheduler_read` triggered `OwnerChange`
    // and overwrote `AgentSnapshot.input_evidence` with a narrow `RecentBriefs`
    // cut, wiping out `stage4-ctx-turn-1..=6` and forcing `CoverageMiss` on Turn N+1!
    let external = runtime
        .enqueue(MessageEnvelope::new(
            &scope.agent_id,
            MessageKind::WebhookEvent,
            MessageOrigin::Webhook {
                source: "github".into(),
                event_type: Some("push".into()),
            },
            AuthorityClass::ExternalEvidence,
            Priority::Normal,
            MessageBody::Text {
                text: "stage4-external-append".into(),
            },
        ))
        .await?;

    let mut mutation = runtime.begin_mutation().await?;
    let now = runtime.now();
    // Pre-warm `work`, `tasks` (including recovery source coverage for `external`),
    // and `scheduling` once, then verify `AgentSnapshot.input_evidence` still holds
    // all 6 context turns and its `Arc` + `PublicationToken` never churn across
    // warm, evicted, and re-warmed `prepare_scheduler_read` calls.
    let warm_read = mutation
        .prepare_scheduler_read(Some(&external), Default::default(), Default::default(), now)
        .await?;
    let root_before = mutation.capture_published_root()?;
    let context_inputs_before = root_before
        .input_evidence
        .as_ref()
        .context("published context input_evidence missing after enqueue + scheduler read")?
        .clone();
    assert!(
        mutation.capture_input_evidence()?.lookup(&turn6_key)?.is_some(),
        "Stage 4 prepare_scheduler_read after external enqueue must not wipe out 6-turn context input_evidence"
    );
    mutation
        .prepare_owner_scheduling_only_request(&SchedulingCaptureRequest::current())
        .await?;
    assert_eq!(warm_read.projection.active_timers, 1);
    assert!(warm_read
        .observability_briefs
        .iter()
        .any(|row| row.locator.key.id == brief_id));
    assert_eq!(
        crate::runtime::provider_recovery::captured_message(&warm_read.inputs, &external.id)?
            .map(|msg| msg.id),
        Some(external.id.clone())
    );
    assert!(
        warm_read.inputs.lookup(&turn6_key).is_err(),
        "narrow scheduler inputs must not drag historical context turns into scheduler read"
    );

    // 2. Evict `VersionedEvidenceCache` completely and re-run `prepare_scheduler_read`:
    //    must produce identical projection & briefs while keeping `AgentSnapshot` untouched.
    runtime
        .inner
        .runtime_db
        .evidence_cache()
        .evict_agent(&scope.agent_id);
    let misses_before_evicted = runtime.inner.runtime_db.evidence_cache().stats().misses;
    let evicted_read = mutation
        .prepare_scheduler_read(Some(&external), Default::default(), Default::default(), now)
        .await?;
    assert!(
        runtime.inner.runtime_db.evidence_cache().stats().misses > misses_before_evicted,
        "evicted scheduler read should repopulate VersionedEvidenceCache from SQLite"
    );
    assert_eq!(evicted_read.projection, warm_read.projection);

    // 3. Re-run warm again and verify zero new body misses + preserved context root!
    let misses_before_rewarm = runtime.inner.runtime_db.evidence_cache().stats().misses;
    let hits_before_rewarm = runtime.inner.runtime_db.evidence_cache().stats().hits;
    let rewarm_read = mutation
        .prepare_scheduler_read(Some(&external), Default::default(), Default::default(), now)
        .await?;
    let after_rewarm = runtime.inner.runtime_db.evidence_cache().stats();
    assert_eq!(after_rewarm.misses, misses_before_rewarm);
    assert!(after_rewarm.hits > hits_before_rewarm);
    assert_eq!(rewarm_read.projection, warm_read.projection);

    let root_after = mutation.capture_published_root()?;
    assert_eq!(
        root_after.token, root_before.token,
        "Stage 4 scheduler read must not churn AgentSnapshot PublicationToken"
    );
    assert!(
        Arc::ptr_eq(
            root_after.input_evidence.as_ref().unwrap(),
            &context_inputs_before
        ),
        "Stage 4 scheduler read must not overwrite resident 6-window context input_evidence"
    );
    assert!(mutation
        .capture_input_evidence()?
        .lookup(&turn6_key)?
        .is_some());

    drop(mutation);
    runtime.cancel_timer(&timer.id).await?;
    Ok(())
}

#[tokio::test]
async fn prepare_scheduler_read_rejects_same_control_revision_cross_domain_drift() -> Result<()> {
    let (_home, runtime) = stage4_fixture();
    let mut mutation = runtime.begin_mutation().await?;
    // Clear the pre-raw-insert resident baseline so `prepare_owner_input_request`
    // loads the 6 newly seeded historical turns from SQLite.
    mutation.unprepare_input_evidence_fixture().await?;
    // Ensure all resident domains (`work`, `tasks`, `scheduling`) are prepared once.
    let _ = mutation
        .prepare_scheduler_read(None, Default::default(), Default::default(), runtime.now())
        .await?;
    let agent_id = mutation.state.id.clone();

    for (table, kind) in [
        ("work_domain_current", "work"),
        ("task_domain_current", "task"),
        ("scheduling_domain_current", "scheduling"),
    ] {
        let original_rev: i64 = runtime.inner.runtime_db.transaction(|tx| {
            let rev: i64 = tx.query_row(
                &format!("SELECT revision FROM {table} WHERE agent_id = ?1"),
                [&agent_id],
                |row| row.get(0),
            )?;
            tx.execute(
                &format!("UPDATE {table} SET revision = revision + 1 WHERE agent_id = ?1"),
                [&agent_id],
            )?;
            Ok(rev)
        })?;

        let err = mutation
            .prepare_scheduler_read(None, Default::default(), Default::default(), runtime.now())
            .await
            .err()
            .with_context(|| format!("expected cross-domain drift rejection for {table}"))?;
        let scoped_err = err
            .downcast_ref::<ScopedEvidenceReadError>()
            .with_context(|| {
                format!("expected ScopedEvidenceReadError for {table}, got {err:#}")
            })?;
        match (kind, scoped_err) {
            ("work", ScopedEvidenceReadError::WorkPublicationMismatch { .. })
            | ("task", ScopedEvidenceReadError::TaskPublicationMismatch { .. })
            | ("scheduling", ScopedEvidenceReadError::SchedulingPublicationMismatch { .. }) => {}
            other => anyhow::bail!("unexpected drift error classification: {other:?}"),
        }

        runtime.inner.runtime_db.transaction(|tx| {
            tx.execute(
                &format!("UPDATE {table} SET revision = ?2 WHERE agent_id = ?1"),
                rusqlite::params![&agent_id, original_rev],
            )?;
            Ok(())
        })?;
    }

    // Once durable revisions match resident snapshots again, preparation succeeds.
    let recovered = mutation
        .prepare_scheduler_read(None, Default::default(), Default::default(), runtime.now())
        .await?;
    assert_eq!(recovered.state.id, agent_id);
    Ok(())
}

#[tokio::test]
async fn stage4_claim_reverifies_competing_higher_priority_input_and_settles_claimed_dispatch_idempotently(
) -> Result<()> {
    let (_home, runtime) = stage4_fixture();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let agent_id = runtime.instance_agent_id().to_owned();

    let normal = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("op-normal".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "normal candidate".into(),
            },
        ))
        .await?;

    // Inject a competing higher-priority `Interject` input between Stage 4
    // scheduler planning and `commit_message_claim`: in-writer/pre-commit claim
    // re-verification must abandon the stale `normal` claim and replan onto `urgent`!
    let urgent_id_holder = Arc::new(std::sync::Mutex::new(None));
    let urgent_id_writer = Arc::clone(&urgent_id_holder);
    *runtime
        .inner
        .claim_snapshot_before_commit
        .lock()
        .expect("claim hook mutex") = Some(Box::new(move |rt, _| {
        Box::pin(async move {
            let urgent = rt
                .enqueue(MessageEnvelope::new(
                    "scheduler-stage4",
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: Some("op-urgent".into()),
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Interject,
                    MessageBody::Text {
                        text: "urgent interject".into(),
                    },
                ))
                .await?;
            *urgent_id_writer.lock().unwrap() = Some(urgent.id);
            Ok(())
        })
    }));

    // First poll observes the competing `Interject` candidate at claim
    // re-verification and aborts the stale `normal` claim (`RunLoopPoll::Idle`);
    // the immediately following poll claims the higher-priority `urgent` input.
    let first_poll = SchedulerDecisionExecutor::new(&runtime).poll().await?;
    assert!(
        matches!(first_poll, RunLoopPoll::Idle),
        "stale normal claim must yield Idle when competing Interject arrives before commit"
    );
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime).poll().await?
    else {
        anyhow::bail!("expected higher-priority replanned message claim on next poll");
    };
    let urgent_id = urgent_id_holder
        .lock()
        .unwrap()
        .clone()
        .expect("competing urgent message enqueued");
    assert_eq!(
        scheduled.message.id, urgent_id,
        "claim re-verification must replan onto higher-priority Interject rather than committing stale normal candidate"
    );
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&normal.id)?
            .map(|entry| entry.status),
        Some(QueueEntryStatus::Queued),
        "unclaimed normal candidate must remain Queued"
    );

    // #5947 invariant: once claimed (`Dequeued`), retrying `begin_dispatch_turn`
    // under the same active run must return the exact original `(turn_id, turn_index)`
    // idempotently without re-dispatching or allocating a second Turn.
    let first_started = runtime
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
    let second_started = runtime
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
    assert_eq!(second_started, first_started);
    let turn_count: i64 = runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM turn_records WHERE agent_id = ?1",
        [&agent_id],
        |row| row.get(0),
    )?;
    assert_eq!(turn_count, 1);

    drop(scheduled);
    Ok(())
}

#[tokio::test]
async fn task_result_routing_succeeds_without_published_resident_input_evidence() -> Result<()> {
    let (_home, runtime) = stage4_fixture();
    let agent_id = runtime.instance_agent_id().to_owned();
    let work_owner = runtime
        .create_work_item("stage4 routing owner".into(), None, None, Vec::new())
        .await?;

    let mut message = MessageEnvelope::new(
        &agent_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "stage4-routed-task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finished".into(),
        },
    );
    message.task_id = Some("stage4-routed-task".into());
    message.work_item_id = Some(work_owner.id.clone());
    message.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    message.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
    message.metadata = Some(serde_json::json!({
        "task_id": "stage4-routed-task",
        "task_kind": "child_agent_task",
        "task_status": TaskStatus::Completed,
        "task_summary": "finished",
        "work_item_id": work_owner.id,
        "task_detail": {
            "rejoin_obligation_id": "stage4-routed-task",
            "rejoin_generation": 1,
            "parent_turn_id": "stage4-parent-turn"
        }
    }));

    let mut candidate = crate::runtime::tasks::task_from_message(&message, &agent_id)?;
    candidate.parent_message_id = None;
    runtime
        .persist_task_transition(&candidate, "task_completed")
        .await?;
    {
        let mut mutation = runtime.begin_mutation().await?;
        let original = PreparedDbWrite::message(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            runtime.now(),
            message.clone(),
            Vec::new(),
        )?;
        mutation.commit_prepared_evidence(original, None).await?;
    }
    let persisted = runtime
        .storage()
        .read_message_by_id(&message.id)?
        .context("persisted TaskResult source missing")?;
    let at = runtime.now();
    let settlement = runtime
        .apply_task_result_operation((&persisted.id, at), || {
            crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                task_id: candidate.id.clone(),
                message: Box::new(persisted.clone()),
                at,
            }
        })
        .await?
        .record()?
        .clone()
        .context("pending settlement missing")?;
    runtime
        .complete_work_item(work_owner.id.clone(), Vec::new())
        .await?;

    // Unprepare `AgentSnapshot.input_evidence` completely and verify both
    // `acquire_task_result_owner` and `acquire_task_result_routing` succeed!
    {
        let mut mutation = runtime.begin_mutation().await?;
        mutation.unprepare_input_evidence_fixture().await?;
    }
    assert!(runtime
        .inner
        .mutation_owner
        .capture()?
        .unwrap()
        .input_evidence
        .is_none());

    let owner_read = runtime.acquire_task_result_owner(&settlement).await?;
    assert_eq!(
        owner_read.disposition()?,
        Some(crate::runtime_db::TaskResultSettlementDisposition::OwnerClosed)
    );
    let mut duplicate_candidate = candidate.clone();
    duplicate_candidate.status = TaskStatus::Running;
    let routing_read = runtime
        .acquire_task_result_routing(&persisted, &duplicate_candidate)
        .await?;
    assert!(routing_read.should_ignore());
    assert!(
        runtime
            .inner
            .mutation_owner
            .capture()?
            .unwrap()
            .input_evidence
            .is_none(),
        "TaskResult routing must never require or populate AgentSnapshot.input_evidence"
    );
    Ok(())
}
