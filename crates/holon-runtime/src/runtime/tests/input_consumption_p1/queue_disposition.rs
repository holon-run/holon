use super::*;
use crate::runtime_db::{
    persistence::{PersistenceCertainty, PersistenceFailure, PersistenceFailurePhase},
    queue_source::{PendingSourceFailure, PendingSourceRead},
    rejected_source_fault_fixture::{arm, Fault},
};
use holon_domain::{QueueDispositionReason as Reason, QueueDispositionSeverity as Severity};
use rusqlite::{ffi, params};

fn queued_prompt(text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    )
}

#[tokio::test]
async fn sqlite_ioerr_leaves_rejected_head_pending_and_returns_original_error() {
    rejected_head_write_failure(
        Fault::IoErr,
        ffi::SQLITE_IOERR,
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
    )
    .await;
}

#[tokio::test]
async fn surfaced_sqlite_busy_leaves_rejected_head_pending_and_returns_original_error() {
    rejected_head_write_failure(
        Fault::Busy,
        ffi::SQLITE_BUSY,
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
    )
    .await;
}

#[tokio::test]
async fn uncommitted_quarantine_with_lost_confirmation_returns_original_error() {
    rejected_head_write_failure(
        Fault::CommitUnknownRolledBack,
        ffi::SQLITE_IOERR,
        PersistenceCertainty::Indeterminate,
        PersistenceFailurePhase::Commit,
    )
    .await;
}

async fn rejected_head_write_failure(
    fault: Fault,
    expected_code: i32,
    expected_certainty: PersistenceCertainty,
    expected_phase: PersistenceFailurePhase,
) {
    let fixture = RejectedHead::new().await;
    let db = fixture.runtime.runtime_db();
    let scope = fixture
        .runtime
        .begin_mutation()
        .await
        .unwrap()
        .input_evidence_scope();
    let fault = arm(db.path(), &fixture.head.id, fault);
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(&fixture.runtime);
    let Err(error) = executor.poll().await else {
        panic!("a failed quarantine must return the original write error");
    };
    fault.assert_consumed_once();
    let failure = error.downcast_ref::<PersistenceFailure>().unwrap();
    assert_eq!(failure.certainty(), expected_certainty);
    assert_eq!(failure.phase(), expected_phase);
    match error.downcast_ref::<rusqlite::Error>() {
        Some(rusqlite::Error::SqliteFailure(code, message)) => {
            assert_eq!(code.extended_code, expected_code);
            assert_eq!(message.as_deref(), Some(Fault::ERROR_MESSAGE));
        }
        other => panic!("missing original SQLite error: {other:?}"),
    }

    fixture.assert_pending_without_disposition().await;
    assert!(!db
        .rejected_pending_source_quarantine_committed(
            &scope,
            &fixture.head.id,
            PendingSourceFailure::Missing,
        )
        .unwrap());
}

#[tokio::test]
async fn external_sqlite_writer_returns_busy_without_quarantining_or_consuming_tail() {
    let fixture = RejectedHead::new().await;
    let db = fixture.runtime.runtime_db();
    let scope = fixture
        .runtime
        .begin_mutation()
        .await
        .unwrap()
        .input_evidence_scope();
    let PendingSourceRead::Rejected(reason, version) = db
        .selected_pending_source(&scope, &fixture.head.id)
        .unwrap()
    else {
        panic!("fixture head must require quarantine");
    };
    assert_eq!(reason, PendingSourceFailure::Missing);

    let runtime = fixture.runtime.clone();
    let error = with_external_sqlite_writer(db.path(), move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                scheduler_executor::SchedulerDecisionExecutor::new(&runtime)
                    .poll()
                    .await
                    .err()
                    .expect("poll must surface contention before the lock is released")
            })
    });
    assert_sqlite_lock_error(&error);
    let failure = error.downcast_ref::<PersistenceFailure>().unwrap();
    assert_eq!(failure.phase(), PersistenceFailurePhase::Callback);
    assert_eq!(
        failure.certainty(),
        PersistenceCertainty::DefinitelyNotCommitted
    );
    fixture.assert_pending_without_disposition().await;

    let executor = scheduler_executor::SchedulerDecisionExecutor::new(&fixture.runtime);
    let scheduler_executor::RunLoopPoll::Message(scheduled) = executor.poll().await.unwrap() else {
        panic!("retry must quarantine the same head and select the healthy tail");
    };
    assert_eq!(scheduled.message.id, fixture.tail.id);
    assert_eq!(fixture.provider.call_count().await, 0);
    assert_eq!(
        db.queue_entries()
            .latest(&fixture.head.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Quarantined
    );
    assert!(
        !db.quarantine_rejected_pending_source(
            &scope,
            &fixture.head.id,
            &version,
            reason,
            fixture.runtime.now()
        )
        .unwrap(),
        "a replay must not dispose the same head again"
    );
    process_scheduled(&fixture.runtime, scheduled).await;
    assert_eq!(fixture.provider.call_count().await, 1);
    assert_eq!(
        db.queue_entries()
            .latest(&fixture.tail.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );
    let page = db
        .queue_dispositions("default", &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].decision.message_id, fixture.head.id);
    assert_eq!(page.entries[0].decision.reason_code, Reason::SourceMissing);
    let audit = disposition_audit(&db);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].kind, "queue.message_dead_lettered");
    assert_eq!(audit[0].data["message_id"], fixture.head.id);
}

#[tokio::test]
async fn committed_quarantine_with_lost_confirmation_advances_without_replay() {
    let fixture = RejectedHead::new().await;
    let db = fixture.runtime.runtime_db();
    let scope = fixture
        .runtime
        .begin_mutation()
        .await
        .unwrap()
        .input_evidence_scope();
    let fault = arm(db.path(), &fixture.head.id, Fault::CommitUnknownCommitted);
    let executor = scheduler_executor::SchedulerDecisionExecutor::new(&fixture.runtime);
    let scheduler_executor::RunLoopPoll::Message(scheduled) = executor.poll().await.unwrap() else {
        panic!("the reconciled quarantine must not gate the healthy tail");
    };
    assert_eq!(scheduled.message.id, fixture.tail.id);
    assert_eq!(fixture.provider.call_count().await, 0);
    assert!(db
        .rejected_pending_source_quarantine_committed(
            &scope,
            &fixture.head.id,
            PendingSourceFailure::Missing,
        )
        .unwrap());
    assert_eq!(
        db.queue_entries()
            .latest(&fixture.head.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Quarantined,
    );
    process_scheduled(&fixture.runtime, scheduled).await;
    assert_eq!(fixture.provider.call_count().await, 1);
    assert_eq!(
        db.queue_entries()
            .latest(&fixture.tail.id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed,
    );
    fault.assert_consumed_once();
    let page = db
        .queue_dispositions("default", &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].decision.message_id, fixture.head.id);
    assert_eq!(page.entries[0].decision.reason_code, Reason::SourceMissing);
    let audit = disposition_audit(&db);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].kind, "queue.message_dead_lettered");
    assert_eq!(audit[0].data["message_id"], fixture.head.id);
}

fn disposition_audit(db: &crate::runtime_db::RuntimeDb) -> Vec<holon_domain::AuditEvent> {
    db.audit_events()
        .recent(Some("default"), 100)
        .unwrap()
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                "queue.message_degraded" | "queue.message_dead_lettered"
            )
        })
        .collect()
}

struct RejectedHead {
    _home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    runtime: RuntimeHandle,
    provider: Arc<CountingProvider>,
    head: MessageEnvelope,
    tail: MessageEnvelope,
}

impl RejectedHead {
    async fn assert_pending_without_disposition(&self) {
        let db = self.runtime.runtime_db();
        for message in [&self.head, &self.tail] {
            assert_eq!(
                db.queue_entries()
                    .latest(&message.id)
                    .unwrap()
                    .unwrap()
                    .status,
                QueueEntryStatus::Queued
            );
        }
        assert!(db
            .queue_dispositions("default", &Default::default())
            .unwrap()
            .unwrap()
            .entries
            .is_empty());
        assert!(disposition_audit(&db).is_empty());
        assert_eq!(self.provider.call_count().await, 0);
    }

    async fn new() -> Self {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let provider = Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "processed",
        });
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            context_config(),
        )
        .unwrap();
        isolate_test_user_home(&runtime);
        let head = runtime
            .enqueue(queued_prompt("missing source"))
            .await
            .unwrap();
        let tail = runtime
            .enqueue(queued_prompt("healthy tail"))
            .await
            .unwrap();
        let db = runtime.runtime_db();
        db.transaction(|tx| {
            assert_eq!(
                tx.execute("DELETE FROM messages WHERE evidence_id=?1", [&head.id])?,
                1,
            );
            Ok(())
        })
        .unwrap();

        Self {
            _home: home,
            _workspace: workspace,
            runtime,
            provider,
            head,
            tail,
        }
    }
}

/// Runs on an explicit stack: the hook drives a competing claim inside the
/// stale claim path, and that nested async state machine
/// overflows the default 2 MiB libtest thread stack under CI profiles, so the
/// stack margin stays expressed here like `input_consumption_p2`.
#[test]
fn overlapping_claims_commit_the_degradation_and_deliver_the_head_once() {
    let thread = std::thread::Builder::new()
        .name("queue-overlapping-claims".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build overlapping-claims runtime")
                .block_on(async {
                    Box::pin(overlapping_claims_scenario()).await;
                });
        })
        .expect("spawn overlapping-claims thread");
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

async fn overlapping_claims_scenario() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "processed",
    });
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        context_config(),
    )
    .unwrap();
    isolate_test_user_home(&runtime);
    let mut source = queued_prompt("deliver the degraded head once");
    source.task_id = Some("fixture-missing-optional-task".into());
    let head = runtime.enqueue(source).await.unwrap();
    let tail = runtime
        .enqueue(queued_prompt("healthy tail"))
        .await
        .unwrap();
    let head_id = head.id.clone();
    let winner = Arc::new(Mutex::new(None));
    let captured_winner = winner.clone();
    *runtime.inner.claim_snapshot_before_commit.lock().unwrap() =
        Some(Box::new(move |runtime, _| {
            Box::pin(async move {
                // Commit the competing claim before the stale plan resumes,
                // but keep its turn unstarted until the loser has returned.
                let claimed =
                    tokio::spawn(async move { Box::pin(claim_model_input(&runtime)).await })
                        .await
                        .unwrap();
                assert_eq!(claimed.message.id, head_id);
                assert!(claimed.dispatch_plan.current_input_notice.is_some());
                assert!(claimed.message.task_id.is_none());
                assert!(captured_winner.lock().await.replace(claimed).is_none());
                Ok(())
            })
        }));

    let executor = scheduler_executor::SchedulerDecisionExecutor::new(&runtime);
    assert!(
        matches!(
            executor.poll().await.unwrap(),
            scheduler_executor::RunLoopPoll::Idle
        ),
        "the stale claim must return without a second dispatch",
    );
    let db = runtime.runtime_db();
    assert_eq!(
        db.queue_entries().latest(&head.id).unwrap().unwrap().status,
        QueueEntryStatus::Dequeued,
    );
    assert_eq!(
        db.queue_entries().latest(&tail.id).unwrap().unwrap().status,
        QueueEntryStatus::Queued,
    );
    assert_eq!(provider.call_count().await, 0);
    let claimed = winner.lock().await.take().unwrap();
    process_scheduled(&runtime, claimed).await;
    let next = Box::pin(claim_model_input(&runtime)).await;
    assert_eq!(next.message.id, tail.id);
    assert_eq!(provider.call_count().await, 1);
    process_scheduled(&runtime, next).await;
    assert_eq!(provider.call_count().await, 2);

    for message in [&head, &tail] {
        assert_eq!(
            db.queue_entries()
                .latest(&message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed,
        );
    }
    let page = db
        .queue_dispositions("default", &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].decision.message_id, head.id);
    assert_eq!(
        page.entries[0].decision.reason_code,
        Reason::LinkedTargetMissing,
    );
    let events = db.audit_events().recent(Some("default"), 100).unwrap();
    for message in [&head, &tail] {
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event.kind == "queue_entry_claimed" && event.data["message_id"] == message.id
                })
                .count(),
            1,
        );
    }
}

#[tokio::test]
async fn cold_recovery_retires_dead_lettered_timer_wake_without_the_envelope() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let open = || {
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("processed")),
            "default".into(),
            context_config(),
        )
        .unwrap();
        isolate_test_user_home(&runtime);
        runtime
    };
    let runtime = open();
    let mut timer = runtime
        .schedule_timer(86_400_000, Some(86_400_000), None)
        .await
        .unwrap();
    runtime.fire_timer_record(&mut timer).await.unwrap();
    let db = runtime.runtime_db();
    let wake = db.timers().pending_wake(&timer.id).unwrap().unwrap();
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM messages WHERE evidence_id=?1",
            [&wake.message_id],
        )?;
        Ok(())
    })
    .unwrap();
    let healthy = runtime
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "healthy".into(),
            },
        ))
        .await
        .unwrap();
    let scheduled = claim_model_input(&runtime).await;
    assert_eq!(scheduled.message.id, healthy.id);
    process_scheduled(&runtime, scheduled).await;
    drop(runtime);

    let recovered = open();
    let db = recovered.runtime_db();
    assert_eq!(
        db.queue_entries()
            .latest(&wake.message_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Quarantined
    );
    assert!(db.timers().pending_wake(&timer.id).unwrap().is_none());
    recovered.fire_timer_record(&mut timer).await.unwrap();
    assert_ne!(
        db.timers()
            .pending_wake(&timer.id)
            .unwrap()
            .unwrap()
            .message_id,
        wake.message_id
    );
}

#[tokio::test]
async fn pending_membership_survives_cold_retry_and_warm_tail_does_not_gate_head() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let open = || {
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("processed")),
            "default".into(),
            context_config(),
        )
        .unwrap();
        isolate_test_user_home(&runtime);
        runtime
    };
    let prompt = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
    };
    let runtime = open();
    let head = runtime.enqueue(prompt("first")).await.unwrap();
    drop(runtime);

    let runtime = open();
    runtime.enqueue(head.clone()).await.unwrap();
    assert_eq!(runtime.agent_state().await.unwrap().pending, 1);
    let tail = runtime.enqueue(prompt("unselected")).await.unwrap();
    let after_tail = runtime.enqueue(prompt("second")).await.unwrap();
    let db = runtime.runtime_db();
    db.transaction(|tx| {
        tx.execute("DELETE FROM messages WHERE evidence_id=?1", [&tail.id])?;
        Ok(())
    })
    .unwrap();
    let first = claim_model_input(&runtime).await;
    assert_eq!(first.message.id, head.id);
    process_scheduled(&runtime, first).await;
    let second = claim_model_input(&runtime).await;
    assert_eq!(second.message.id, after_tail.id);
    assert_eq!(
        db.queue_entries().latest(&tail.id).unwrap().unwrap().status,
        QueueEntryStatus::Quarantined
    );
    process_scheduled(&runtime, second).await;
    assert_eq!(runtime.agent_state().await.unwrap().pending, 0);
}

#[tokio::test]
async fn selected_queue_disposition_is_local_across_cold_start() {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(CountingProvider {
        calls: Mutex::new(0),
        reply: "healthy tail handled",
    });
    let open = || {
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            context_config(),
        )
        .unwrap();
        isolate_test_user_home(&runtime);
        runtime
    };
    let runtime = open();
    let timer = Box::pin(runtime.schedule_timer(86_400_000, None, None))
        .await
        .unwrap();
    let prompt = |text| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text },
        )
    };
    let mut cases = Vec::new();
    for (reason, protocol_kind) in [
        (Reason::SourceInvalidPayload, None),
        (Reason::SourceMissing, None),
        (Reason::SourcePruned, None),
        (Reason::SourceAgentMismatch, None),
        (Reason::SourceIncarnationMismatch, None),
        (
            Reason::RequiredProtocolUnproven,
            Some(MessageKind::TaskStatus),
        ),
        (Reason::RequiredProtocolUnproven, Some(MessageKind::Control)),
        (
            Reason::RequiredProtocolUnproven,
            Some(MessageKind::TimerTick),
        ),
        (
            Reason::RequiredProtocolUnproven,
            Some(MessageKind::CallbackEvent),
        ),
        (
            Reason::RequiredProtocolUnproven,
            Some(MessageKind::SystemTick),
        ),
        (
            Reason::RequiredProtocolUnproven,
            Some(MessageKind::InternalFollowup),
        ),
    ] {
        let mut bad = prompt("do not deliver this".to_owned());
        if let Some(kind) = &protocol_kind {
            bad.kind = kind.clone();
        }
        if bad.kind == MessageKind::TaskStatus {
            bad.origin = MessageOrigin::Task {
                task_id: "typed-status-without-payload".to_owned(),
            };
            bad.authority_class = AuthorityClass::RuntimeInstruction;
        }
        if bad.kind == MessageKind::TimerTick {
            bad.origin = MessageOrigin::Timer {
                timer_id: timer.id.clone(),
            };
            bad.authority_class = AuthorityClass::RuntimeInstruction;
            bad = bad.with_admission(
                MessageDeliverySurface::TimerScheduler,
                AdmissionContext::RuntimeOwned,
            );
            bad.metadata = Some(serde_json::json!({
                "timer_id": timer.id,
                "timer_fire_count": 1,
            }));
        }
        if bad.kind == MessageKind::CallbackEvent {
            bad.origin = MessageOrigin::Callback {
                descriptor_id: "fixture-callback".to_owned(),
                source: None,
            };
            bad.authority_class = AuthorityClass::IntegrationSignal;
            bad = bad.with_admission(
                MessageDeliverySurface::HttpCallbackWake,
                AdmissionContext::ExternalTriggerCapability,
            );
            bad.metadata = Some(serde_json::json!({"wait_id": "missing-exact-wait"}));
        }
        if matches!(
            bad.kind,
            MessageKind::SystemTick | MessageKind::InternalFollowup
        ) {
            bad.origin = MessageOrigin::System {
                subsystem: if bad.kind == MessageKind::SystemTick {
                    "work_queue"
                } else {
                    "followup"
                }
                .to_owned(),
            };
            bad.authority_class = AuthorityClass::RuntimeInstruction;
            bad = bad.with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            );
            bad.work_item_id = Some("missing-work-target".to_owned());
            if bad.kind == MessageKind::SystemTick {
                bad.metadata = Some(serde_json::json!({"work_queue": {
                    "reason": "queued_available",
                    "work_item_id": "missing-work-target",
                    "work_item_revision": 1,
                    "work_item_generation": 1,
                }}));
            }
        }
        let bad = runtime.enqueue(bad).await.unwrap();
        let tail = runtime
            .enqueue(prompt(format!("healthy tail {}", cases.len())))
            .await
            .unwrap();
        cases.push((bad.id, tail.id, reason, protocol_kind));
    }
    let generation = runtime.inner.identity_incarnation;
    runtime
        .runtime_db()
        .transaction(|tx| {
            tx.execute_batch("DROP INDEX idx_messages_agent_trusted_operator;")?;
            for (bad, _, reason, _) in &cases {
                match reason {
                    Reason::SourceInvalidPayload => {
                        tx.execute(
                            "UPDATE messages SET payload_json='{' WHERE evidence_id=?1",
                            [bad],
                        )?;
                    }
                    Reason::SourceMissing | Reason::SourcePruned => {
                        tx.execute("DELETE FROM messages WHERE evidence_id=?1", [bad])?;
                        if *reason == Reason::SourcePruned {
                            tx.execute(
                                "INSERT INTO input_evidence_prune_tombstones
                                 (agent_id,identity_incarnation,family,record_id,prune_revision)
                                 VALUES ('default',?1,'message',?2,1)",
                                params![generation, bad],
                            )?;
                        }
                    }
                    Reason::SourceAgentMismatch => {
                        tx.execute(
                            "UPDATE messages SET agent_id='unrelated-owner' WHERE evidence_id=?1",
                            [bad],
                        )?;
                    }
                    Reason::SourceIncarnationMismatch => {
                        tx.execute(
                            "UPDATE messages SET identity_incarnation=identity_incarnation+1
                             WHERE evidence_id=?1",
                            [bad],
                        )?;
                    }
                    Reason::RequiredProtocolUnproven => {}
                    _ => unreachable!(),
                }
            }
            Ok(())
        })
        .unwrap();
    drop(runtime);

    let runtime = open();
    let db = runtime.runtime_db();
    assert!(db.timers().pending_wake(&timer.id).unwrap().is_none());
    assert_eq!(
        runtime.agent_state().await.unwrap().pending,
        2 * cases.len()
    );
    for (bad, tail, reason, _) in &cases {
        let scheduled = claim_model_input(&runtime).await;
        assert_eq!(&scheduled.message.id, tail, "after {reason:?}");
        assert!(scheduled.dispatch_plan.current_input_notice.is_none());
        process_scheduled(&runtime, scheduled).await;
        assert_eq!(
            db.queue_entries().latest(tail).unwrap().unwrap().status,
            QueueEntryStatus::Processed
        );
        assert_eq!(
            db.queue_entries().latest(bad).unwrap().unwrap().status,
            QueueEntryStatus::Quarantined
        );
    }
    let page = db
        .queue_dispositions("default", &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(page.entries.len(), cases.len());
    for (bad, _, reason, kind) in &cases {
        let decision = &page
            .entries
            .iter()
            .find(|row| row.decision.message_id == *bad)
            .unwrap()
            .decision;
        assert_eq!(decision.identity_incarnation, generation);
        assert_eq!(decision.reason_code, *reason);
        assert_eq!(&decision.original_kind, kind);
        if matches!(
            reason,
            Reason::SourceAgentMismatch | Reason::SourceIncarnationMismatch
        ) {
            assert_eq!(decision.severity, Severity::Security);
            assert!(!serde_json::to_string(decision)
                .unwrap()
                .contains("unrelated-owner"));
        }
    }
    assert_eq!(provider.call_count().await, cases.len());
}
