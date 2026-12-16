use super::*;
use crate::runtime_db::task_result_settlement::TaskResultSettlementDisposition;

const RESULT: &str = "busy-real-evidence";

#[derive(Default)]
struct DeliveryProbe {
    provider: FailureProvider,
    expected: Mutex<Option<(crate::runtime_db::RuntimeDb, String, String)>>,
}

impl DeliveryProbe {
    async fn result_requests(&self) -> usize {
        self.provider
            .requests
            .lock()
            .await
            .iter()
            .filter(|text| text.contains(RESULT))
            .count()
    }
}

#[async_trait::async_trait]
impl AgentProvider for DeliveryProbe {
    async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
        // Check the durable admission at dispatch, not just after settlement.
        let response = self.provider.complete_turn(request).await?;
        if self
            .provider
            .requests
            .lock()
            .await
            .last()
            .unwrap()
            .contains(RESULT)
        {
            let (db, id, root) = self
                .expected
                .lock()
                .await
                .take()
                .expect("unadmitted or duplicate delivery");
            let admitted = db
                .task_result_settlements()
                .latest_for_message(&id)
                .unwrap()
                .unwrap();
            assert_eq!(admitted.state, TaskResultSettlementState::CallerAdmitted);
            assert_eq!(admitted.activation_id.as_ref(), Some(&root));
            assert_eq!(admitted.last_recovery_root_attempt_id.as_ref(), Some(&root));
            assert_eq!(admitted.recovery_attempts, 1);
            assert!(admitted.disposition.is_none());
        }
        Ok(response)
    }
}

#[tokio::test(start_paused = true)]
async fn fresh_command_survives_busy_before_recovery_admission() {
    let provider = Arc::new(DeliveryProbe::default());
    let mut harness = LifecycleHarness::with_provider(provider.clone());
    let runtime = harness.runtime();
    let owner = ready_owner(runtime).await;
    let effect = tempfile::NamedTempFile::new().unwrap();
    let path = effect.path().to_str().unwrap().replace('\'', "'\\''");
    let cmd = format!("printf x >> '{path}' && printf {RESULT}");
    let (task, result) = run_command_with_delivery(runtime, Some(&owner), cmd, false).await;
    let assert_one_effect = || assert_eq!(std::fs::read(effect.path()).unwrap(), b"x");
    assert_one_effect();
    advance_to_result_due(&harness, &result).await;
    let original = latest(runtime, &result.id);
    let assert_pending = |runtime: &RuntimeHandle, obligation| {
        let pending = latest(runtime, &result.id);
        assert_eq!(pending.state, TaskResultSettlementState::PersistedPending);
        assert_eq!(pending.message_id, result.id);
        assert_eq!(pending.task_id, task.id);
        assert_eq!(pending.result_identity, original.result_identity);
        assert_eq!(pending.source, original.source);
        assert_eq!(pending.rejoin_generation, original.rejoin_generation);
        assert_eq!(pending.work_item_id.as_ref(), Some(&owner.id));
        assert!(pending.activation_id.is_none());
        assert!(pending.last_recovery_root_attempt_id.is_none());
        assert!(pending.disposition.is_none());
        assert_eq!(pending.recovery_attempts, 0);
        assert_eq!(
            runtime
                .runtime_db()
                .task_result_settlements()
                .classify_obligation(&pending, None, Some(&owner.id))
                .unwrap(),
            obligation
        );
    };
    assert_pending(runtime, TaskResultObligation::Recoverable);
    crate::runtime::tests::fail_wake_before_admission(&mut harness, &result.id).await;
    let runtime = harness.runtime();
    assert_pending(runtime, TaskResultObligation::Recoverable);
    assert!(provider.provider.requests.lock().await.is_empty());
    assert_one_effect();
    harness.advance(Duration::from_secs(31)).await;
    assert!(runtime.emit_due_task_result_recovery().await.unwrap());
    let mut entries = Vec::new();
    let scheduled = loop {
        assert!(entries.len() < 4, "no recovery root: {entries:?}");
        let next = claim_model(runtime).await;
        entries.push(next.message.origin.clone());
        if !matches!(
            &next.message.origin,
            MessageOrigin::System { subsystem } if subsystem == "work_queue"
        ) {
            break next;
        }
        process(runtime, next).await;
        assert_one_effect();
        assert_pending(runtime, TaskResultObligation::Recoverable);
        assert_eq!(provider.result_requests().await, 0, "{entries:?}");
    };
    assert!(
        matches!(
            &scheduled.message.origin,
            MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
        ),
        "{entries:?}"
    );
    let Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) = scheduled
        .dispatch_plan
        .execution_admission_provenance
        .as_ref()
    else {
        panic!("missing canonical recovery attempt");
    };
    let root = activation_id.clone();
    // The wake claim protects the obligation, but isn't caller admission.
    assert_pending(
        runtime,
        TaskResultObligation::InFlight {
            activation_id: root.clone(),
        },
    );
    assert_eq!(provider.result_requests().await, 0);
    *provider.expected.lock().await = Some((
        runtime.runtime_db().clone(),
        result.id.clone(),
        root.clone(),
    ));
    process(runtime, scheduled).await;
    let delivered = latest(runtime, &result.id);
    assert_recovery_snapshot(runtime, &delivered);
    assert_eq!(delivered.result_identity, original.result_identity);
    assert_eq!(delivered.source, original.source);
    assert_eq!(delivered.rejoin_generation, original.rejoin_generation);
    assert_eq!(delivered.work_item_id, original.work_item_id);
    assert_eq!(
        delivered.last_recovery_root_attempt_id.as_ref(),
        Some(&root)
    );
    assert_eq!(delivered.activation_id.as_ref(), Some(&root));
    assert_eq!(delivered.recovery_attempts, 1);
    assert_eq!(delivered.state, TaskResultSettlementState::Settled);
    assert_eq!(
        delivered.disposition,
        Some(TaskResultSettlementDisposition::ModelDelivered)
    );
    assert_eq!(provider.result_requests().await, 1);
    assert!(provider.expected.lock().await.is_none());
    assert_one_effect();
    harness.restart();
    let runtime = harness.runtime();
    runtime.recover_scheduler_bootstrap_claims().await.unwrap();
    harness.advance(Duration::from_secs(600)).await;
    assert!(!runtime.emit_due_task_result_recovery().await.unwrap());
    assert_eq!(latest(runtime, &result.id), delivered);
    assert_eq!(
        runtime.storage().read_message_by_id(&result.id).unwrap(),
        Some(result)
    );
    assert_eq!(
        runtime
            .task_record(&task.id)
            .await
            .unwrap()
            .unwrap()
            .parent_message_id,
        task.parent_message_id
    );
    assert_eq!(provider.result_requests().await, 1);
    assert_one_effect();
}
