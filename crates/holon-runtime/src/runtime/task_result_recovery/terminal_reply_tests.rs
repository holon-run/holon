use super::*;
use crate::runtime::{WaitForRegistrationOutcome, WaitForWakeKind};
use crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition as Disposition;
use crate::types::AgentMessageDeliveryState;

#[derive(Default)]
struct UnboundLiveReplyProvider {
    runtime: Mutex<Option<RuntimeHandle>>,
    owner: Mutex<Option<WorkItemRecord>>,
    reply: Mutex<Option<(TaskRecord, String)>>,
    recorded: FailureProvider,
}

#[async_trait::async_trait]
impl AgentProvider for UnboundLiveReplyProvider {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        let material = request.material.clone();
        let first = self.recorded.requests.lock().await.is_empty();
        let mut response = self.recorded.complete_turn(request).await?;
        response.material = material;
        if first {
            let runtime = self.runtime.lock().await.clone().unwrap();
            let owner = self.owner.lock().await.clone().unwrap();
            *self.reply.lock().await = Some(
                Box::pin(reply_result_with_binding(
                    &runtime,
                    &owner,
                    "unbound-live-reply",
                    false,
                ))
                .await,
            );
            response.blocks = (0..2)
                .map(|index| ModelBlock::ToolUse {
                    id: format!("live-reply-safe-point-{index}"),
                    name: "GetAgent".into(),
                    input: serde_json::json!({}),
                    kind: crate::provider::ModelToolCallKind::Function,
                    provider_data: None,
                })
                .collect();
        }
        Ok(response)
    }
}

#[tokio::test(start_paused = true)]
async fn unbound_old_parent_reply_joins_only_its_captured_live_owner() {
    for same_owner in [true, false] {
        let provider = Arc::new(UnboundLiveReplyProvider::default());
        let harness = LifecycleHarness::with_provider(provider.clone());
        let runtime = harness.runtime();
        {
            // This fixture exercises a public-tool continuation, not prompt exhaustion.
            let mut context = runtime.inner.context_config.write().await;
            context.prompt_budget_estimated_tokens += 32_768;
            context.turn_projection_min_budget = context.prompt_budget_estimated_tokens;
            context.turn_projection_max_budget = context.prompt_budget_estimated_tokens;
        }
        *provider.runtime.lock().await = Some(runtime.clone());
        let owner = runtime
            .create_work_item(
                "live reply owner".into(),
                Some(WorkItemPlanStatus::Ready),
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        let reply_owner = if same_owner {
            owner.clone()
        } else {
            runtime
                .create_work_item(
                    "unrelated captured reply owner".into(),
                    Some(WorkItemPlanStatus::Ready),
                    None,
                    Vec::new(),
                )
                .await
                .unwrap()
        };
        *provider.owner.lock().await = Some(reply_owner);
        let mut prompt = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "continue this work".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        prompt.work_item_id = Some(owner.id.clone());
        runtime.enqueue(prompt).await.unwrap();
        let scheduled = claim_model(runtime).await;
        process(runtime, scheduled).await;
        *provider.runtime.lock().await = None;
        let (task, reply_id) = provider.reply.lock().await.clone().unwrap();
        let requests = provider.recorded.requests.lock().await;
        assert_eq!(
            requests.len(),
            2,
            "live fixture must reach the next provider safe point: {:?}",
            runtime.storage().read_recent_events(8).unwrap()
        );
        assert!(!requests[0].contains("repeated-reply-evidence"));
        assert_eq!(
            requests[1].matches("repeated-reply-evidence").count(),
            usize::from(same_owner),
            "only the captured receiver owner may consume an unbound reply"
        );
        assert!(runtime
            .storage()
            .read_message_by_id(&reply_id)
            .unwrap()
            .unwrap()
            .work_item_id
            .is_none());
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&reply_id)
                .unwrap()
                .unwrap()
                .status,
            if same_owner {
                QueueEntryStatus::Interjected
            } else {
                QueueEntryStatus::Queued
            }
        );
        assert_eq!(
            runtime
                .runtime_db()
                .agent_message_deliveries()
                .latest_for_message(&reply_id)
                .unwrap()
                .unwrap()
                .state,
            if same_owner {
                AgentMessageDeliveryState::Consumed
            } else {
                AgentMessageDeliveryState::Queued
            }
        );
        let result_id = task.parent_message_id.as_deref().unwrap();
        let due = latest(runtime, result_id).next_recheck_at.unwrap();
        harness
            .advance((due - harness.now()).to_std().unwrap() + std::time::Duration::from_secs(1))
            .await;
        let emitted = runtime.emit_due_task_result_recovery().await.unwrap();
        let result = latest(runtime, result_id);
        // An open owner reconciles its result through a recovery continuation.
        assert_eq!(emitted, same_owner);
        assert_eq!(result.state, TaskResultSettlementState::PersistedPending);
        assert_eq!(result.disposition, None);
    }
}

pub(super) async fn dropped_reply(
    harness: &LifecycleHarness,
    with_audit_event: bool,
) -> (WorkItemRecord, TaskRecord, String) {
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item(
            "reply owner awaiting approval".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let (task, reply_id) = reply_result(runtime, &owner).await;
    // A pre-upgrade runtime rejected this reply before its WorkItem could run.
    let mut entry = runtime
        .runtime_db()
        .queue_entries()
        .latest(&reply_id)
        .unwrap()
        .unwrap();
    entry.status = QueueEntryStatus::Dropped;
    entry.updated_at = runtime.now();
    let events = with_audit_event
        .then(|| {
            AuditEvent::legacy(
                "scheduler_authority_input_rejected",
                serde_json::json!({
                    "message_id": reply_id,
                    "agent_id": "default",
                    "reason": "canonical_internal_followup_work_item_not_runnable",
                    "queue_disposition": "dropped",
                }),
            )
        })
        .into_iter()
        .collect();
    runtime
        .commit_queue_settlement(entry, events, true)
        .await
        .unwrap();
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&reply_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Dropped
    );
    let delivery = runtime
        .runtime_db()
        .agent_message_deliveries()
        .latest_for_message(&reply_id)
        .unwrap()
        .unwrap();
    assert_eq!(delivery.state, AgentMessageDeliveryState::Failed);
    assert!(!delivery.retryable);
    (owner, task, reply_id)
}

#[tokio::test(start_paused = true)]
async fn queued_reply_waits_for_owner_without_blocking_sleep_or_losing_delivery() {
    for explicit_owner in [true, false] {
        Box::pin(assert_queued_reply_waits_for_owner(explicit_owner)).await;
    }
}

async fn assert_queued_reply_waits_for_owner(explicit_owner: bool) {
    let mut harness = LifecycleHarness::with_provider(Arc::new(
        crate::provider::StubProvider::new("fixture reply"),
    ));
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item(
            "reply owner awaiting approval".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let (_, reply_id) =
        reply_result_with_binding(runtime, &owner, "waiting-owner-reply", explicit_owner).await;
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(runtime);
    let mut waiting = scheduler_executor::WaitingReplyQueue::default();
    assert!(matches!(
        executor
            .poll_with_waiting_replies(&mut waiting)
            .await
            .unwrap(),
        scheduler_executor::RunLoopPoll::Idle
    ));
    assert!(waiting.ids.contains(&reply_id));
    let projection = runtime
        .prepare_idle_scheduler_projection_with_replies(&mut waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(projection.projection.queue_len, 0);
    assert!(executor
        .transition_run_loop_idle_to_sleep_with_replies(None, &waiting)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&reply_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );

    let prompt = runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: "foreground prompt".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            ),
        )
        .await
        .unwrap();
    let scheduled = claim_model(runtime).await;
    assert_eq!(scheduled.message.id, prompt.id);
    process(runtime, scheduled).await;

    harness.restart();
    let runtime = harness.runtime();
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(runtime);
    let mut waiting = scheduler_executor::WaitingReplyQueue::default();
    assert!(matches!(
        executor
            .poll_with_waiting_replies(&mut waiting)
            .await
            .unwrap(),
        scheduler_executor::RunLoopPoll::Idle
    ));
    assert!(waiting.ids.contains(&reply_id));
    runtime
        .update_work_item_fields(
            owner.id.clone(),
            None,
            Some(WorkItemPlanStatus::Ready),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(executor
        .transition_run_loop_idle_to_sleep_with_replies(None, &waiting)
        .await
        .unwrap()
        .is_none());
    let scheduled = claim_model(runtime).await;
    assert_eq!(scheduled.message.id, reply_id);
    process(runtime, scheduled).await;
    assert_eq!(
        runtime
            .runtime_db()
            .agent_message_deliveries()
            .latest_for_message(&reply_id)
            .unwrap()
            .unwrap()
            .state,
        AgentMessageDeliveryState::Consumed
    );
}

#[tokio::test(start_paused = true)]
async fn waiting_reply_allows_other_work_to_receive_an_idle_tick() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item(
            "reply owner".into(),
            Some(WorkItemPlanStatus::NeedsInput),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let (_, reply_id) = reply_result(runtime, &owner).await;
    let other = runtime
        .create_work_item(
            "runnable work".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(runtime);
    let mut waiting = scheduler_executor::WaitingReplyQueue::default();
    assert!(matches!(
        executor
            .poll_with_waiting_replies(&mut waiting)
            .await
            .unwrap(),
        scheduler_executor::RunLoopPoll::Idle
    ));
    assert!(waiting.ids.contains(&reply_id));
    assert!(runtime
        .maybe_emit_pending_system_tick_with_replies(None, &mut waiting)
        .await
        .unwrap());
    let tick = runtime
        .storage()
        .read_recent_messages(16)
        .unwrap()
        .into_iter()
        .find(|message| {
            message.kind == MessageKind::SystemTick
                && message.work_item_id.as_deref() == Some(other.id.as_str())
        })
        .expect("runnable work received a durable tick");
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&tick.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&reply_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Queued
    );
}

async fn wait_for_reply(
    runtime: &RuntimeHandle,
    owner: Option<&str>,
    task: &TaskRecord,
) -> WaitForRegistrationOutcome {
    runtime
        .register_wait_for_outcome(
            "default",
            owner.map(str::to_owned),
            WaitForWakeKind::TaskResult,
            Some(task.id.clone()),
            "receive exact reply".into(),
            None,
        )
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn scanner_settles_dropped_reply_once_by_owner_state() {
    for with_audit_event in [false, true] {
        for expected in [
            Disposition::InvalidOrStale,
            Disposition::OwnerClosed,
            Disposition::OwnerMissing,
        ] {
            Box::pin(assert_scanner_settles_dropped_reply(
                expected,
                with_audit_event,
            ))
            .await;
        }
    }
}

async fn assert_scanner_settles_dropped_reply(expected: Disposition, with_audit_event: bool) {
    let provider = Arc::new(FailureProvider::default());
    let mut harness = LifecycleHarness::with_provider(provider.clone());
    let (owner, task, reply_id) = dropped_reply(&harness, with_audit_event).await;
    let runtime = harness.runtime();
    let message_id = task.parent_message_id.as_deref().unwrap();
    let record = latest(runtime, message_id);
    assert_eq!(record.state, TaskResultSettlementState::PersistedPending);
    assert_eq!(record.work_item_id.as_deref(), Some(owner.id.as_str()));
    let reply = runtime
        .storage()
        .read_message_by_id(&reply_id)
        .unwrap()
        .unwrap();
    let queue = runtime
        .runtime_db()
        .queue_entries()
        .latest(&reply_id)
        .unwrap()
        .unwrap();
    let delivery = runtime
        .runtime_db()
        .agent_message_deliveries()
        .latest_for_message(&reply_id)
        .unwrap()
        .unwrap();
    match expected {
        Disposition::InvalidOrStale => {
            assert_dropped_wait_unavailable(runtime, Some(&owner.id), &task).await;
            runtime
                .register_wait_for_outcome(
                    "default",
                    Some(owner.id.clone()),
                    WaitForWakeKind::OperatorInput,
                    None,
                    "unrelated wait".into(),
                    None,
                )
                .await
                .unwrap();
        }
        Disposition::OwnerClosed => {
            runtime
                .complete_work_item(owner.id.clone(), Vec::new())
                .await
                .unwrap();
        }
        Disposition::OwnerMissing => {
            // Model a historical reference to an owner that no longer exists.
            runtime
                .runtime_db()
                .transaction(|tx| {
                    assert_eq!(
                        tx.execute(
                            "DELETE FROM work_items WHERE work_item_id = ?1",
                            [&owner.id]
                        )?,
                        1,
                    );
                    Ok(())
                })
                .unwrap();
        }
        _ => unreachable!(),
    }
    assert_eq!(
        latest(runtime, message_id).state,
        TaskResultSettlementState::PersistedPending,
    );
    advance_past_due(&mut harness, &record).await;
    let runtime = harness.runtime();
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let settled = latest(runtime, message_id);
    assert_eq!(settled.state, TaskResultSettlementState::Settled);
    assert_eq!(settled.disposition, Some(expected));
    assert_eq!(settled.next_recheck_at, None);
    assert_eq!(settled.recovery_attempts, record.recovery_attempts);
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert_eq!(latest(runtime, message_id), settled);
    if expected == Disposition::InvalidOrStale {
        assert!(matches!(
            wait_for_reply(runtime, Some(&owner.id), &task).await,
            WaitForRegistrationOutcome::TaskResultAlreadyConsumed {
                settlement_disposition: Disposition::InvalidOrStale,
                ..
            }
        ));
    }
    assert!(provider.requests.lock().await.is_empty());
    assert_eq!(
        runtime
            .storage()
            .read_message_by_id(&reply_id)
            .unwrap()
            .unwrap(),
        reply
    );
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&reply_id)
            .unwrap()
            .unwrap(),
        queue
    );
    assert_eq!(
        runtime
            .runtime_db()
            .agent_message_deliveries()
            .latest_for_message(&reply_id)
            .unwrap()
            .unwrap(),
        delivery
    );
    let source_ref = format!("message:{reply_id}");
    let memory = runtime
        .get_memory(&source_ref, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(memory.source_ref, source_ref);
    assert!(memory.content.contains("repeated-reply-evidence"));
}

async fn advance_past_due(harness: &mut LifecycleHarness, record: &TaskResultSettlementRecord) {
    let due = record.next_recheck_at.unwrap();
    harness
        .advance((due - harness.now()).to_std().unwrap() + std::time::Duration::from_secs(1))
        .await;
}

async fn assert_dropped_wait_unavailable(
    runtime: &RuntimeHandle,
    owner: Option<&str>,
    task: &TaskRecord,
) {
    assert!(matches!(
        wait_for_reply(runtime, owner, task).await,
        WaitForRegistrationOutcome::TaskResultUnavailable {
            task_id, result_message_id, reason,
        } if task_id == task.id
            && Some(result_message_id.as_str()) == task.parent_message_id.as_deref()
            && reason == "terminal_reply_source_unavailable"
    ));
}

#[tokio::test(start_paused = true)]
async fn historical_dropped_reply_stays_dormant_and_late_wait_is_unavailable() {
    let mut harness = LifecycleHarness::new();
    let (owner, task, _) = dropped_reply(&harness, true).await;
    let message_id = task.parent_message_id.as_deref().unwrap();
    let mut dormant = latest(harness.runtime(), message_id);
    dormant.next_recheck_at = None;
    dormant.deferred_reason = Some("awaiting_exact_waiter".into());
    dormant.deferred_at = Some(harness.now());
    let fixture = dormant.clone();
    let identity = dormant.result_identity.clone();
    crate::runtime::task_result_recovery::budget_tests::owned_task_fixture_write(
        harness.runtime(),
        std::collections::BTreeSet::from([crate::runtime::resident_task::TaskKey::new(
            crate::runtime::resident_task::TaskFamily::ResultSettlement,
            &identity,
        )]),
        move |tx| {
            tx.execute(
                "UPDATE task_result_settlements
                 SET next_recheck_at = NULL, deferred_reason = ?2, deferred_at = ?3, payload_json = ?4
                 WHERE result_identity = ?1",
                rusqlite::params![
                    fixture.result_identity,
                    fixture.deferred_reason,
                    fixture.deferred_at.map(|at| at.to_rfc3339()),
                    serde_json::to_string(&fixture)?,
                ],
            )?;
            Ok(())
        },
    )
    .await;
    harness.restart();
    let runtime = harness.runtime();
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let before = harness.snapshot();
    assert_dropped_wait_unavailable(runtime, Some(&owner.id), &task).await;
    assert_dropped_wait_unavailable(runtime, None, &task).await;
    harness.assert_unchanged(&before);
    assert_eq!(latest(runtime, message_id), dormant);
}

#[tokio::test(start_paused = true)]
async fn dropped_reply_does_not_settle_while_activation_is_open() {
    let mut harness = LifecycleHarness::new();
    let (_, task, _) = dropped_reply(&harness, false).await;
    let message_id = task.parent_message_id.as_deref().unwrap();
    let record = latest(harness.runtime(), message_id);
    advance_past_due(&mut harness, &record).await;
    let runtime = harness.runtime();
    let turn_id = record.source.parent_turn_id().unwrap();
    let attempt_fixture = serde_json::json!({
        "attempt_id": "dropped-reply-open",
        "agent_id": "default",
        "turn_id": turn_id,
        "source_message_id": message_id,
        "source": {
            "identity": {"kind": "queue_message", "message_id": message_id},
            "generation": 1
        },
        "binding": {"kind": "agent_lifecycle", "agent_id": "default"},
        "provenance": {"origin": "system", "trust": "runtime_instruction", "priority": "next"},
        "admitted_fences": {"source_revision": 1, "agent_control_revision": 1, "host_registry_revision": 1},
        "state": "open",
        "admitted_at": harness.now().to_rfc3339(),
    });
    let attempt: crate::domain::execution_protocol::ExecutionAttempt =
        serde_json::from_value(attempt_fixture).unwrap();
    use crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence;
    use crate::runtime_db::input_evidence_writes::acknowledge_input_evidence_tx;
    let db = runtime.inner.runtime_db.clone();
    runtime
        .begin_mutation()
        .await
        .unwrap()
        .commit_input_evidence(crate::ids::audit_event_id(), move |scope| {
            db.transaction(|tx| {
                tx.execute(
                    "INSERT INTO execution_protocol_attempts (
                       agent_id, attempt_id, lifecycle_state, source_identity_json,
                       source_generation, recovery_of_attempt_id, terminal_outcome_id, payload_json
                     ) VALUES ('default', 'dropped-reply-open', 'open', ?1, 1, NULL, NULL, ?2)",
                    rusqlite::params![
                        serde_json::to_string(&attempt.source.identity)?,
                        serde_json::to_string(&attempt)?,
                    ],
                )?;
                acknowledge_input_evidence_tx(
                    tx,
                    scope,
                    (),
                    &[CanonicalInputEvidence::Attempt(attempt.clone())],
                )
            })
        })
        .await
        .unwrap();
    let due = harness.now();
    assert!(!runtime
        .runtime_db()
        .task_result_settlements()
        .recovery_can_converge(&record, due)
        .unwrap());
    assert!(!runtime.converge_task_result(&record, due).await.unwrap());
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    let pending = latest(runtime, message_id);
    assert_eq!(pending.state, TaskResultSettlementState::PersistedPending);
    assert_eq!(pending.disposition, None);
    assert_eq!(pending.recovery_attempts, record.recovery_attempts);
}

#[tokio::test(start_paused = true)]
async fn terminal_reply_without_recovery_authorization_is_unavailable() {
    for status in [
        QueueEntryStatus::Dropped,
        QueueEntryStatus::Aborted,
        QueueEntryStatus::Quarantined,
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let owner = runtime
            .create_work_item(
                "unproven reply".into(),
                Some(WorkItemPlanStatus::Ready),
                None,
                Vec::new(),
            )
            .await
            .unwrap();
        let (task, reply_id) = reply_result(runtime, &owner).await;
        let reply = runtime
            .storage()
            .read_message_by_id(&reply_id)
            .unwrap()
            .unwrap();
        remove_source(runtime, &reply, status).await;
        let before = harness.snapshot();
        assert!(matches!(
            wait_for_reply(runtime, Some(&owner.id), &task).await,
            WaitForRegistrationOutcome::TaskResultUnavailable { .. }
        ));
        harness.assert_unchanged(&before);
    }
}
