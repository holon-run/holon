use super::*;
use crate::runtime::tests::support::LifecycleHarness;
use crate::runtime_db::input_evidence_writes::acknowledge_input_evidence_tx;
use crate::runtime_db::task_result_settlement::{
    charge_recovery_admission_tx, TaskResultSettlementState,
};
use crate::runtime_db::TaskResultSettlementRecord;
use crate::types::{
    TaskKind, TaskRecord, TaskStatus, WaitConditionKind, WaitConditionRecord, WaitConditionStatus,
    WakeSource, WorkItemRecord,
};

#[cfg(holon_lib_test_shard = "a")]
#[path = "budget_tests/writer_contention_fixture.rs"]
mod writer_contention_fixture;

async fn pending_command_result(
    runtime: &RuntimeHandle,
    task_id: &str,
    now: DateTime<Utc>,
) -> TaskResultSettlementRecord {
    pending_non_reply(runtime, task_id, now, TaskKind::CommandTask).await
}

async fn pending_non_reply(
    runtime: &RuntimeHandle,
    task_id: &str,
    now: DateTime<Utc>,
    kind: TaskKind,
) -> TaskResultSettlementRecord {
    let mut signal = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "secret command output must not appear in diagnostics".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    signal.task_id = Some(task_id.into());
    let task = TaskRecord {
        id: task_id.into(),
        agent_id: "default".into(),
        kind: kind.clone(),
        status: TaskStatus::Completed,
        created_at: now,
        updated_at: now,
        parent_message_id: Some(signal.id.clone()),
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({
            "rejoin_obligation_id": task_id, "rejoin_generation": 1, "parent_turn_id": "parent",
            "terminal_reentry": kind == TaskKind::ActorInvocation
        })),
        recovery: None,
    };
    runtime
        .persist_task_transition_with_message(&task, "task_status_updated", &signal)
        .await
        .unwrap();
    let signal = runtime
        .storage()
        .read_message_by_id(&signal.id)
        .unwrap()
        .unwrap();
    assert!(signal.message_seq.is_some());
    runtime
        .apply_task_result_operation((&task.id, &signal, now), || {
            crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                task_id: task.id.clone(),
                message: Box::new(signal.clone()),
                at: now,
            }
        })
        .await
        .unwrap()
        .record()
        .unwrap()
        .as_ref()
        .unwrap()
        .clone()
}

// Legacy fixture fields have no equivalent native operation (including None).
pub(in crate::runtime) async fn owned_settlement_write(
    runtime: &RuntimeHandle,
    result_identity: &str,
    write: impl FnMut(&rusqlite::Transaction<'_>) -> anyhow::Result<()> + Send + 'static,
) {
    use crate::runtime::resident_task::{TaskFamily, TaskKey};
    owned_task_fixture_write(
        runtime,
        std::collections::BTreeSet::from([TaskKey::new(
            TaskFamily::ResultSettlement,
            result_identity,
        )]),
        write,
    )
    .await;
}

pub(in crate::runtime) async fn owned_task_fixture_write(
    runtime: &RuntimeHandle,
    keys: std::collections::BTreeSet<crate::runtime::resident_task::TaskKey>,
    mut write: impl FnMut(&rusqlite::Transaction<'_>) -> anyhow::Result<()> + Send + 'static,
) {
    use crate::runtime::resident_task::TaskCaptureRequest;
    use crate::runtime_db::task_snapshot::{
        prepare_task_write_tx, register_task_writes_with_budget_tx, TaskDomainLoadRequest,
    };

    let mut mutation = runtime.begin_mutation().await.unwrap();
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy().unwrap();
    let load = TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            required_keys: keys.clone(),
            recovery_source_ids: Default::default(),
        },
        record_limit,
        byte_limit,
    };
    mutation
        .prepare_owner_task_domain_request(&load)
        .await
        .unwrap();
    let db = runtime.inner.runtime_db.clone();
    let ledger = runtime.inner.input_evidence_budget.clone();
    mutation
        .commit_input_evidence(crate::ids::audit_event_id(), move |scope| {
            db.transaction(|tx| {
                let proof = prepare_task_write_tx(tx, scope, &keys)?;
                write(tx)?;
                let state =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                        .scope_facts()?
                        .state
                        .context("settlement fixture has no canonical State")?;
                let facts =
                    register_task_writes_with_budget_tx(tx, &proof, &keys, &state, &load, &ledger)?;
                let mut acknowledged = acknowledge_input_evidence_tx(tx, scope, (), &[])?;
                acknowledged.task_delta = Some(facts.delta);
                Ok(acknowledged)
            })
        })
        .await
        .unwrap();
}

async fn exhaust(runtime: &RuntimeHandle, record: &TaskResultSettlementRecord) {
    let mut now = record.next_recheck_at.unwrap();
    for attempt in 1..=5 {
        let result_identity = record.result_identity.clone();
        owned_settlement_write(runtime, &record.result_identity, move |tx| {
            assert!(charge_recovery_admission_tx(
                tx,
                &result_identity,
                &format!("root-{attempt}"),
                now,
            )?);
            Ok(())
        })
        .await;
        now = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&record.message_id)
            .unwrap()
            .unwrap()
            .next_recheck_at
            .unwrap_or(now);
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn paused_diagnostic_preserves_unit_result_through_runtime_write_and_noop() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let record = pending_command_result(
        runtime,
        "paused-unit-result",
        harness.now() - chrono::Duration::seconds(2000),
    )
    .await;
    exhaust(runtime, &record).await;
    runtime
        .publish_paused_task_result_diagnostics("default")
        .await
        .unwrap();
    let marked = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&record.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(marked.recovery_diagnostic_at, Some(harness.now()));
    assert_eq!(marked.state, TaskResultSettlementState::PersistedPending);
    assert_eq!(marked.recovery_attempts, 5);
    for epoch in [marked.recovery_epoch, marked.recovery_epoch + 1] {
        let now = harness.now() + chrono::Duration::seconds(1);
        runtime
            .apply_task_result_operation((&record.result_identity, epoch, now), || {
                crate::runtime_db::transitions::TaskResultOperation::MarkRecoveryDiagnostic {
                    result_identity: record.result_identity.clone(),
                    epoch,
                    now,
                }
            })
            .await
            .unwrap()
            .unit()
            .unwrap();
    }
    runtime
        .publish_paused_task_result_diagnostics("default")
        .await
        .unwrap();
    let unchanged = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&record.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        unchanged.recovery_diagnostic_at,
        marked.recovery_diagnostic_at
    );
    assert_eq!(unchanged.updated_at, marked.updated_at);
    assert_eq!(runtime.storage().read_recent_briefs(20).unwrap().len(), 1);
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn dispatch_prepare_surfaces_registered_dependency_write_across_the_frozen_clock() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let record = pending_command_result(
        runtime,
        "reload-dependency",
        harness.now() - chrono::Duration::seconds(2000),
    )
    .await;
    let source = runtime
        .storage()
        .read_message_by_id(&record.message_id)
        .unwrap()
        .unwrap();
    let request = crate::runtime::resident_task::TaskCaptureRequest {
        recovery_source_ids: std::collections::BTreeSet::from([source.id.clone()]),
        ..crate::runtime::resident_task::TaskCaptureRequest::current()
    };
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let at = harness.now();
    mutation
        .prepare_dispatch_tasks(&request, Some(at))
        .await
        .unwrap();
    let baseline = std::sync::Arc::clone(
        mutation
            .capture_published_root()
            .unwrap()
            .tasks
            .as_ref()
            .unwrap(),
    );
    let baseline_recheck = baseline
        .coverage()
        .result_metadata
        .get(&record.result_identity)
        .unwrap()
        .next_recheck_at;
    drop(mutation);

    // One real registered transaction write changes the tracked dependency.
    let charge_at = harness.now();
    let result_identity = record.result_identity.clone();
    owned_settlement_write(runtime, &record.result_identity, move |tx| {
        assert!(charge_recovery_admission_tx(
            tx,
            &result_identity,
            "reload-dependency-root",
            charge_at,
        )?);
        Ok(())
    })
    .await;
    let charged = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&record.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(charged.recovery_attempts, 1);
    assert_eq!(
        charged.last_recovery_root_attempt_id.as_deref(),
        Some("reload-dependency-root")
    );

    // The next preparation must surface the registered write, never the
    // pre-write domain, while recovery preparation stays available.
    let later = charge_at + chrono::Duration::seconds(1);
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation
        .prepare_dispatch_tasks(&request, Some(later))
        .await
        .unwrap();
    let after = mutation.capture_published_root().unwrap();
    let tasks = after.tasks.as_ref().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&baseline, tasks));
    assert!(
        tasks.coverage().recovery_sources.contains_key(&source.id),
        "recovery source observation missing after the registered write"
    );
    let metadata = tasks
        .coverage()
        .result_metadata
        .get(&record.result_identity)
        .unwrap();
    assert_ne!(metadata.next_recheck_at, baseline_recheck);
    assert_eq!(metadata.next_recheck_at, charged.next_recheck_at);

    // Once the write is incorporated, the reuse fast path serves the same
    // facts again without touching the tasks table.
    runtime
        .inner
        .runtime_db
        .transaction(|tx| {
            tx.execute_batch("ALTER TABLE tasks RENAME TO tasks_capture_forbidden")?;
            Ok(())
        })
        .unwrap();
    mutation
        .prepare_dispatch_tasks(&request, Some(later + chrono::Duration::milliseconds(1)))
        .await
        .unwrap();
    let reused = mutation.capture_published_root().unwrap();
    assert!(std::sync::Arc::ptr_eq(
        tasks,
        reused.tasks.as_ref().unwrap()
    ));
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn rejected_non_reply_pauses_before_first_root_and_survives_restart() {
    let mut harness = LifecycleHarness::new();
    crate::runtime::tests::support::persist_completed_task_parent_fixture(
        harness.runtime(),
        "parent",
        None,
    )
    .await
    .unwrap();
    let record = pending_non_reply(
        harness.runtime(),
        "existing-agent-without-reply",
        harness.now() - chrono::Duration::seconds(120),
        TaskKind::ActorInvocation,
    )
    .await;
    for cycle in 0..4 {
        if cycle == 1 {
            harness.restart();
        }
        harness.advance(std::time::Duration::from_secs(31)).await;
        assert!(!harness
            .runtime()
            .emit_due_task_result_recovery()
            .await
            .unwrap());
        let paused = harness
            .runtime()
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&record.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(paused.state, TaskResultSettlementState::PersistedPending);
        assert_eq!(paused.recovery_attempts, 0);
        assert_eq!(paused.last_recovery_root_attempt_id, None);
        assert_eq!(paused.next_recheck_at, None);
        assert!(paused.recovery_paused_at.is_some());
        assert_eq!(
            paused.deferred_reason.as_deref(),
            Some("non_reply_source_not_admissible")
        );
    }
    let briefs = harness.runtime().storage().read_recent_briefs(20).unwrap();
    assert_eq!(briefs.len(), 1);
    assert!(briefs[0].text.contains("non_reply_source_not_admissible"));
    assert!(briefs[0].text.contains("attempts=0/5"));
    assert!(harness
        .runtime()
        .runtime_db()
        .task_result_settlements()
        .rearm_recovery("default", &record.result_identity, harness.now())
        .unwrap());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn paused_scanner_reports_once_without_queueing_or_exposing_result_content() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let record = pending_command_result(
        &runtime,
        "paused-task",
        harness.now() - chrono::Duration::seconds(2000),
    )
    .await;
    exhaust(&runtime, &record).await;
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let briefs = runtime.storage().read_recent_briefs(20).unwrap();
    assert_eq!(briefs.len(), 1);
    assert!(briefs[0].text.contains(&record.result_identity));
    assert!(briefs[0].text.contains("--rearm-task-result"));
    assert!(!briefs[0].text.contains("secret command output"));
    assert!(briefs[0].turn_id.is_none());
    assert!(outstanding_recovery_message_id(
        &runtime,
        "default",
        None,
        &recovery_owner_key(&record),
    )
    .unwrap()
    .is_none());
    let mut paused = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&record.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(paused.state, TaskResultSettlementState::PersistedPending);
    assert!(paused.recovery_diagnostic_at.is_some());
    // Simulate a crash after the Brief/event committed, before its report marker.
    paused.recovery_diagnostic_at = None;
    owned_settlement_write(runtime, &record.result_identity, move |tx| {
        tx.execute(
            "UPDATE task_result_settlements SET recovery_diagnostic_at = NULL, payload_json = ?2
         WHERE result_identity = ?1",
            rusqlite::params![
                paused.result_identity,
                serde_json::to_string(&paused).unwrap()
            ],
        )?;
        Ok(())
    })
    .await;
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert_eq!(runtime.storage().read_recent_briefs(20).unwrap().len(), 1);
    let report =
        scheduler_recovery_report(runtime.storage(), runtime.runtime_db(), "default").unwrap();
    assert_eq!(report.pending_task_results.len(), 1);
    assert_eq!(report.pending_task_results[0].recovery_attempts, 5);
    assert!(report.pending_task_results[0].recovery_paused_at.is_some());
    assert!(report.pending_task_results[0].next_recheck_at.is_none());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn paused_diagnostic_preserves_deferred_reason_with_legacy_budget_default() {
    for reason in [
        Some("provider_dispatch_rejected"),
        Some("recovery_budget_exhausted"),
        None,
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let record = pending_command_result(
            &runtime,
            "paused-task",
            harness.now() - chrono::Duration::seconds(2000),
        )
        .await;
        exhaust(&runtime, &record).await;
        let mut paused = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&record.message_id)
            .unwrap()
            .unwrap();
        paused.deferred_reason = reason.map(str::to_owned);
        owned_settlement_write(runtime, &record.result_identity, move |tx| {
            tx.execute(
                "UPDATE task_result_settlements SET payload_json = ?2, deferred_reason = ?3
                 WHERE result_identity = ?1",
                rusqlite::params![
                    paused.result_identity,
                    serde_json::to_string(&paused).unwrap(),
                    paused.deferred_reason,
                ],
            )?;
            Ok(())
        })
        .await;

        runtime
            .publish_paused_task_result_diagnostics("default")
            .await
            .unwrap();
        let briefs = runtime.storage().read_recent_briefs(20).unwrap();
        assert_eq!(briefs.len(), 1);
        assert!(briefs[0].text.contains(&format!(
            "reason={},",
            reason.unwrap_or("recovery_budget_exhausted")
        )));
        assert!(!briefs[0].text.contains("secret command output"));
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn paused_diagnostics_drain_beyond_scanner_batch_without_a_timer() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    for index in 0..=RESULT_RECHECK_LIMIT {
        let record = pending_command_result(
            runtime,
            &format!("paused-{index}"),
            harness.now() - chrono::Duration::seconds(2000),
        )
        .await;
        exhaust(runtime, &record).await;
    }
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert_eq!(
        runtime.storage().read_recent_briefs(20).unwrap().len(),
        RESULT_RECHECK_LIMIT + 1,
    );
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .unreported_paused("default", 1)
        .unwrap()
        .is_empty());
    assert!(runtime
        .runtime_db()
        .task_result_settlements()
        .next_recheck_at("default")
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn paused_result_does_not_block_same_owner_new_results_or_charge_scanner_probes() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let now = harness.now() - chrono::Duration::seconds(2000);
    let paused = pending_command_result(&runtime, "paused-task", now).await;
    exhaust(&runtime, &paused).await;
    let fresh = pending_command_result(&runtime, "fresh-task", now).await;
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let fresh = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&fresh.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(fresh.recovery_attempts, 0);
    assert!(outstanding_recovery_message_id(
        &runtime,
        "default",
        None,
        &recovery_owner_key(&fresh),
    )
    .unwrap()
    .is_some());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test]
async fn original_defer_records_resident_publication() -> anyhow::Result<()> {
    use crate::runtime::resident_task::{ResidentTaskDomain, TaskFamily, TaskKey};
    use crate::runtime_db::transitions::{
        PreparedInputTransition, PreparedTaskResultTransition, TaskResultOperation,
    };

    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let now = harness.now();
    {
        let mut mutation = runtime.begin_mutation().await?;
        let parent = crate::runtime_db::prepared_input_evidence::PreparedInputEvidence::turn(
            mutation.input_evidence_scope(),
            crate::ids::audit_event_id(),
            now,
            crate::types::TurnRecord::new("default", "parent", 1),
        )?;
        mutation.commit_prepared_evidence(parent, None).await?;
    }
    let record = pending_command_result(runtime, "publication-task", now).await;
    let owner = &runtime.inner.mutation_owner;
    let before_root = owner.capture()?.unwrap();
    let before_tasks = before_root.tasks.as_ref().unwrap();
    let task_key = TaskKey::new(TaskFamily::Task, &record.task_id);
    let selected = |tasks: &ResidentTaskDomain, key: &TaskKey| {
        tasks
            .selected_install_records()
            .into_iter()
            .find(|fact| &fact.locator.key == key)
            .unwrap()
    };
    let before_task = selected(before_tasks, &task_key);
    let publication_count = || {
        crate::diagnostics::attribution::snapshot()
            .into_iter()
            .find(|sample| sample.name == "runtime.task_result.defer.publication")
            .unwrap()
            .count
    };
    let before = publication_count();
    let deadline = now + chrono::Duration::seconds(RESULT_RECHECK_SECONDS);
    let prepare = |mutation: &crate::runtime::state_mutation::RuntimeMutation| {
        let scope = mutation.input_evidence_scope();
        let operation = TaskResultOperation::Defer {
            message_id: record.message_id.clone(),
            reason: "synthetic".into(),
            at: now,
            deadline,
        };
        let command = PreparedTaskResultTransition::new(scope.agent_id.clone(), operation)?;
        PreparedInputTransition::task_result(
            scope,
            "fixture-defer-publication".into(),
            now,
            command,
        )
    };
    let outcome = {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = prepare(&mutation)?;
        mutation.commit_prepared_task_result(prepared).await?
    };
    let written = outcome.record()?.as_ref().unwrap();
    assert_eq!(written.next_recheck_at, Some(deadline));
    let root = owner.capture()?.unwrap();
    let tasks = root.tasks.as_ref().unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &before_task,
        &selected(tasks, &task_key)
    ));
    let result_key = TaskKey::new(TaskFamily::ResultSettlement, &record.result_identity);
    let result = selected(tasks, &result_key);
    assert_eq!(
        tasks.coverage().result_dependencies[&record.result_identity].result,
        result.locator
    );
    assert_eq!(
        tasks.coverage().revision,
        before_tasks.coverage().revision + 1
    );
    assert_eq!(
        tasks.coverage().result_metadata[&record.result_identity].next_recheck_at,
        Some(deadline)
    );
    let request = {
        let mutation = runtime.begin_mutation().await?;
        mutation.owner_task_load_request()?.0
    };
    runtime.runtime_db().transaction(|tx| {
        let durable = crate::runtime_db::task_snapshot::load_task_domain_snapshot_tx(
            tx,
            tasks.scope(),
            &request,
        )?
        .require_current()?;
        assert_eq!(durable.resident.coverage(), tasks.coverage());
        assert_eq!(selected(&durable.resident, &result_key), result);
        Ok(())
    })?;
    assert!(publication_count() > before);
    let replay = {
        let mut mutation = runtime.begin_mutation().await?;
        let prepared = prepare(&mutation)?;
        mutation.commit_prepared_task_result(prepared).await?
    };
    assert_eq!(replay.record()?.as_ref(), Some(written));
    assert_eq!(
        owner
            .capture()?
            .unwrap()
            .tasks
            .as_ref()
            .unwrap()
            .coverage()
            .revision,
        tasks.coverage().revision
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn scanner_defers_obligation_claimed_by_another_waiter_without_charging() {
    for fault in [None, Some(TransitionFaultPoint::BeforeCacheUpdate)] {
        assert_cross_owner_wait_cancellation_rechecks_result(fault).await;
    }
}

#[cfg(holon_lib_test_shard = "a")]
async fn assert_cross_owner_wait_cancellation_rechecks_result(fault: Option<TransitionFaultPoint>) {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let record = pending_command_result(
        runtime,
        "claimed-task",
        harness.now() - chrono::Duration::seconds(2000),
    )
    .await;
    use crate::runtime_db::transitions::{WaitConditionExpectation, WaitTransitionCommand};

    let waiter = runtime
        .create_work_item("claim task result".into(), None, None, Vec::new())
        .await
        .unwrap();
    let wait = WaitConditionRecord {
        id: "other-owner-wait".into(),
        agent_id: "default".into(),
        work_item_id: Some(waiter.id),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Task,
        source: None,
        subject_ref: Some(record.task_id.clone()),
        waiting_for: "task result".into(),
        wake_sources: vec![WakeSource::TaskResult {
            task_id: record.task_id.clone(),
        }],
        continuation: None,
        created_at: harness.now(),
        updated_at: harness.now(),
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    };
    let mut command = WaitTransitionCommand {
        agent_id: wait.agent_id.clone(),
        work_items: Vec::new(),
        expected_wait_conditions: Vec::new(),
        wait_conditions: vec![wait.clone()],
        timer_wake: None,
        task_result_admission: None,
        agent_state: None,
        audit_events: Vec::new(),
        index_changes: Vec::new(),
        notify_scheduler: true,
        fault: None,
    };
    let commit = runtime
        .begin_mutation()
        .await
        .unwrap()
        .commit_wait_transition(
            crate::ids::audit_event_id(),
            command.clone(),
            Default::default(),
            None,
        )
        .await
        .unwrap();
    runtime.apply_transition_commit(commit).await;

    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let deferred = runtime
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&record.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(deferred, record);
    assert_eq!(
        runtime.inner.task_result_probes.lock().unwrap().pending[&record.result_identity].reason,
        "claimed_by_other_waiter"
    );
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert!(outstanding_recovery_message_id(
        runtime,
        "default",
        None,
        &recovery_owner_key(&record),
    )
    .unwrap()
    .is_none());
    let expected = WaitConditionExpectation {
        id: wait.id.clone(),
        agent_id: wait.agent_id.clone(),
        status: wait.status.clone(),
        updated_at: wait.updated_at,
    };
    let mut cancelled = wait;
    cancelled.status = WaitConditionStatus::Cancelled;
    cancelled.cancelled_at = Some(harness.now());
    command.expected_wait_conditions.push(expected);
    command.wait_conditions = vec![cancelled];
    command.fault = fault;
    let commit = runtime
        .begin_mutation()
        .await
        .unwrap()
        .commit_wait_transition(
            crate::ids::audit_event_id(),
            command,
            Default::default(),
            None,
        )
        .await;
    if fault.is_some() {
        assert!(commit
            .err()
            .expect("publication fault")
            .to_string()
            .contains("publication requires reconciliation"));
        assert!(runtime
            .inner
            .task_result_probes
            .lock()
            .unwrap()
            .pending
            .contains_key(&record.result_identity));
        runtime.reconcile_posture_observation().await.unwrap();
    } else {
        runtime.apply_transition_commit(commit.unwrap()).await;
    }
    assert!(!runtime
        .inner
        .task_result_probes
        .lock()
        .unwrap()
        .pending
        .contains_key(&record.result_identity));
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
}

#[cfg(holon_lib_test_shard = "a")]
#[tokio::test(start_paused = true)]
async fn scanner_uses_obligation_classification_instead_of_queue_progress() {
    for (status, should_recover) in [
        (QueueEntryStatus::Processed, true),
        (QueueEntryStatus::Quarantined, false),
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let record = pending_command_result(
            runtime,
            "queue-progress-task",
            harness.now() - chrono::Duration::seconds(2000),
        )
        .await;
        runtime
            .runtime_db()
            .queue_entries()
            .upsert(&QueueEntryRecord {
                message_id: record.message_id.clone(),
                agent_id: "default".into(),
                priority: Priority::Next,
                status,
                created_at: record.created_at,
                updated_at: harness.now(),
            })
            .unwrap();

        assert_eq!(
            runtime.emit_due_task_result_recovery().await.unwrap(),
            should_recover,
        );
        let deferred = runtime
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(&record.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(deferred.recovery_attempts, 0);
        if should_recover {
            assert_eq!(
                deferred.next_recheck_at,
                Some(harness.now() + chrono::Duration::seconds(RESULT_RECHECK_SECONDS)),
            );
        } else {
            assert_eq!(deferred.state, TaskResultSettlementState::Settled);
            assert_eq!(
                deferred.disposition,
                Some(TaskResultSettlementDisposition::InvalidOrStale)
            );
            assert_eq!(deferred.next_recheck_at, None);
        }
    }
}
