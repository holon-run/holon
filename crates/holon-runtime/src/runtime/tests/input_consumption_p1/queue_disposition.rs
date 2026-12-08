use super::*;
use holon_domain::{QueueDispositionReason as Reason, QueueDispositionSeverity as Severity};
use rusqlite::params;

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
