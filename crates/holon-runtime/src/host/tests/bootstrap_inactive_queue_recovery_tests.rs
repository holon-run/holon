#[cfg(holon_lib_test_shard = "d")]
mod bootstrap_inactive_queue_recovery_tests {
    use super::*;
    use crate::{
        runtime_db::{
            transitions::BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE,
            RuntimeStateTransitionConflict,
        },
        runtime_error::{describe_runtime_error, RuntimeErrorDomain},
    };
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex as StdMutex,
    };
    use tracing_subscriber::prelude::*;

    #[derive(Debug, Clone, Default)]
    struct RecordedWarnEvent {
        message: String,
        fields: BTreeMap<String, String>,
    }

    #[derive(Clone)]
    struct WarnCollector {
        events: Arc<StdMutex<Vec<RecordedWarnEvent>>>,
        bootstrap_warn_tx: tokio::sync::mpsc::UnboundedSender<RecordedWarnEvent>,
    }

    impl WarnCollector {
        fn new() -> (
            Self,
            tokio::sync::mpsc::UnboundedReceiver<RecordedWarnEvent>,
        ) {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            (
                Self {
                    events: Arc::new(StdMutex::new(Vec::new())),
                    bootstrap_warn_tx: tx,
                },
                rx,
            )
        }
    }

    struct FieldVisitor(BTreeMap<String, String>);

    impl tracing::field::Visit for FieldVisitor {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }

        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnCollector {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() != tracing::Level::WARN {
                return;
            }
            let mut visitor = FieldVisitor(BTreeMap::new());
            event.record(&mut visitor);
            let message = visitor.0.remove("message").unwrap_or_default();
            let recorded = RecordedWarnEvent {
                message,
                fields: visitor.0,
            };
            if recorded.message == "runtime automatic recovery bootstrap failed" {
                let _ = self.bootstrap_warn_tx.send(recorded.clone());
            }
            self.events.lock().unwrap().push(recorded);
        }
    }

    fn set_concurrent_run_in_db(db: &RuntimeDb, agent_id: &str, run_id: &str) -> Result<()> {
        db.transaction(|tx| {
            let payload: String = tx.query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id=?1",
                [agent_id],
                |row| row.get(0),
            )?;
            let mut state: crate::types::AgentState = serde_json::from_str(&payload)?;
            state.current_run_id = Some(run_id.to_owned());
            let next_payload = serde_json::to_string(&state)?;
            tx.execute(
                "UPDATE agent_states SET current_run_id=?2, payload_json=?3 WHERE agent_id=?1",
                rusqlite::params![agent_id, run_id, next_payload],
            )?;
            Ok(())
        })
    }

    struct SeededInterruptedHost {
        _home: tempfile::TempDir,
        host: RuntimeHost,
        agent_id: String,
        interrupted_message: MessageEnvelope,
        backlog_message: Option<MessageEnvelope>,
        original_turn_id: String,
    }

    async fn seed_interrupted_dispatch_host(backlog_text: Option<&str>) -> SeededInterruptedHost {
        let (home, host) = canonical_test_host();
        let agent_id = host.config().default_agent_id.clone();
        let runtime = host.default_runtime().await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();

        let loop_gate = runtime.pause_run_loop_for_monitor_test().await;
        let (interrupted_message, original_turn_id) = runtime
            .seed_started_dispatch_turn_for_test(MessageEnvelope::new(
                &agent_id,
                MessageKind::WebhookEvent,
                MessageOrigin::Webhook {
                    source: "fixture".into(),
                    event_type: Some("bootstrap_inactive_queue".into()),
                },
                AuthorityClass::IntegrationSignal,
                Priority::Normal,
                MessageBody::Text {
                    text: "interrupted message requiring bootstrap recovery".into(),
                },
            ))
            .await
            .unwrap();
        let backlog_message = match backlog_text {
            Some(text) => Some(
                runtime
                    .enqueue(MessageEnvelope::new(
                        &agent_id,
                        MessageKind::OperatorPrompt,
                        MessageOrigin::Operator {
                            actor_id: Some("operator".into()),
                            actor_display_name: None,
                        },
                        AuthorityClass::OperatorInstruction,
                        Priority::Normal,
                        MessageBody::Text { text: text.into() },
                    ))
                    .await
                    .unwrap(),
            ),
            None => None,
        };
        runtime.close_execution_admission();
        drop(loop_gate);
        drop(runtime);

        let host = restart_fixture_host(host).await;
        assert_eq!(
            host.runtime_db()
                .queue_entries()
                .latest(&interrupted_message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Dequeued
        );
        if let Some(backlog) = &backlog_message {
            assert_eq!(
                host.runtime_db()
                    .queue_entries()
                    .latest(&backlog.id)
                    .unwrap()
                    .unwrap()
                    .status,
                QueueEntryStatus::Queued
            );
        }
        let checkpoint: String = host
            .runtime_db()
            .with_read(|conn| {
                conn.query_row(
                    "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
                    rusqlite::params![&agent_id, &original_turn_id],
                    |row| row.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(checkpoint, "started");

        SeededInterruptedHost {
            _home: home,
            host,
            agent_id,
            interrupted_message,
            backlog_message,
            original_turn_id,
        }
    }

    #[tokio::test]
    async fn bootstrap_inactive_queue_conflict_on_startup_and_first_rebuild_converges_backlog() {
        let seeded =
            seed_interrupted_dispatch_host(Some("backlogged message after conflict clears")).await;
        let backlog = seeded.backlog_message.as_ref().unwrap();
        let hook_attempts = Arc::new(AtomicUsize::new(0));
        let hook_attempts_ref = hook_attempts.clone();
        seeded
            .host
            .set_bootstrap_inactive_queue_before_commit_hook_for_test(
                &seeded.agent_id,
                Some(Arc::new(move |db, scope| {
                    let attempt = hook_attempts_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    if attempt <= 2 {
                        set_concurrent_run_in_db(
                            db,
                            &scope.agent_id,
                            &format!("run:concurrent-attempt-{attempt}"),
                        )?;
                    }
                    Ok(())
                })),
            );

        // Generation 1 (initial startup) hits a valid same-incarnation conflict.
        let gen1 = seeded.host.default_runtime().await.unwrap();
        let gen1_err = gen1.wait_for_bootstrap().await.unwrap_err();
        let gen1_conflict = gen1_err
            .chain()
            .find_map(|source| source.downcast_ref::<RuntimeStateTransitionConflict>())
            .unwrap_or_else(|| {
                panic!("gen1 wait_for_bootstrap lost typed conflict: {gen1_err:#}")
            });
        assert_eq!(
            gen1_conflict.domain(),
            BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE
        );
        assert_eq!(gen1_conflict.record_id(), seeded.original_turn_id);
        let gen1_desc = describe_runtime_error(&gen1_err);
        assert_eq!(gen1_desc.domain, RuntimeErrorDomain::Conflict);
        assert_eq!(gen1_desc.code, "revision_conflict");
        assert!(gen1_desc.retryable);
        drop(gen1);

        // Without sending any new message or restarting the host, Generation 2
        // also hits a valid binding conflict (preserving retryable classification
        // across wait_for_bootstrap in host recovery), and Generation 3 converges
        // and drains both the interrupted replay and the backlogged message.
        let storage = seeded.host.agent_storage(&seeded.agent_id).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let interrupted_settled = seeded
                .host
                .runtime_db()
                .queue_entries()
                .latest(&seeded.interrupted_message.id)
                .unwrap()
                .is_some_and(|e| {
                    matches!(
                        e.status,
                        QueueEntryStatus::Processed | QueueEntryStatus::Aborted
                    )
                });
            let backlog_done = seeded
                .host
                .runtime_db()
                .queue_entries()
                .latest(&backlog.id)
                .unwrap()
                .is_some_and(|e| e.status == QueueEntryStatus::Processed);
            let events = storage.read_recent_events(128).unwrap();
            let recovered = events
                .iter()
                .any(|event| event.kind == "runtime_loop_recovered");
            if interrupted_settled && backlog_done && recovered {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for automatic recovery convergence: attempts={}, events={:?}",
                hook_attempts.load(Ordering::SeqCst),
                events
                    .iter()
                    .map(|e| e.kind.as_str())
                    .collect::<Vec<_>>(),
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        assert_eq!(
            hook_attempts.load(Ordering::SeqCst),
            3,
            "expected Gen 1 conflict, Gen 2 conflict, and Gen 3 clean commit"
        );
        let events = storage.read_recent_events(128).unwrap();
        let failed_events: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "agent_runtime_loop_failed")
            .collect();
        assert_eq!(
            failed_events.len(),
            2,
            "both Gen 1 and Gen 2 must record retryable conflict loop failures: {failed_events:?}"
        );
        for failed in &failed_events {
            assert_eq!(failed.data["domain"].as_str(), Some("conflict"));
            assert_eq!(failed.data["code"].as_str(), Some("revision_conflict"));
            assert_eq!(failed.data["retryable"].as_bool(), Some(true));
            assert_eq!(
                failed.data["safe_context"]["record_type"].as_str(),
                Some(BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE)
            );
        }

        let recovered_events: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "runtime_loop_recovered")
            .collect();
        assert_eq!(recovered_events.len(), 1);
        assert_eq!(recovered_events[0].data["failed_generation"].as_u64(), Some(1));
        assert_eq!(
            recovered_events[0].data["recovered_generation"].as_u64(),
            Some(3)
        );
        assert_eq!(recovered_events[0].data["attempt"].as_u64(), Some(2));

        // Interruption, queue settlement, and dispatch memory settled exactly once.
        let claim_recovered: Vec<_> = events
            .iter()
            .filter(|event| {
                event.kind == "scheduler_bootstrap_claim_recovered"
                    && event.data["message_id"].as_str()
                        == Some(seeded.interrupted_message.id.as_str())
            })
            .collect();
        assert_eq!(claim_recovered.len(), 1);

        seeded
            .host
            .runtime_db()
            .with_read(|conn| {
                let checkpoint: String = conn.query_row(
                    "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
                    rusqlite::params![&seeded.agent_id, &seeded.original_turn_id],
                    |row| row.get(0),
                )?;
                assert_eq!(checkpoint, "done");
                let episode_receipts: usize = conn.query_row(
                    "SELECT COUNT(*) FROM episode_memory_results WHERE agent_id=?1 AND turn_id=?2",
                    rusqlite::params![&seeded.agent_id, &seeded.original_turn_id],
                    |row| row.get(0),
                )?;
                assert_eq!(episode_receipts, 1);
                Ok(())
            })
            .unwrap();

        let briefs = storage.read_recent_briefs(16).unwrap();
        assert!(briefs
            .iter()
            .any(|b| b.related_message_id.as_deref() == Some(backlog.id.as_str())));

        seeded.host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn continuous_bootstrap_conflict_enforces_backoff_cap_single_recoverer_warnings_wake_and_audit(
    ) {
        if crate::runtime_db::tracing_test_support::run_tracing_test_in_child().unwrap() {
            return;
        }
        // Verify production backoff schedule and 60s cap explicitly.
        assert_eq!(
            PRODUCTION_RUNTIME_RECOVERY_BACKOFF,
            &[
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(30),
                Duration::from_secs(60),
            ]
        );

        let seeded = seed_interrupted_dispatch_host(None).await;
        let (collector, mut warn_rx) = WarnCollector::new();
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(collector.clone()),
        )
        .expect("isolated child process should install tracing subscriber");
        let conflict_enabled = Arc::new(AtomicBool::new(true));
        let conflict_enabled_ref = conflict_enabled.clone();
        let hook_attempts = Arc::new(AtomicUsize::new(0));
        let hook_attempts_ref = hook_attempts.clone();
        let (attempt_tx, mut attempt_rx) = tokio::sync::mpsc::unbounded_channel();

        seeded
            .host
            .set_bootstrap_inactive_queue_before_commit_hook_for_test(
                &seeded.agent_id,
                Some(Arc::new(move |db, scope| {
                    let n = hook_attempts_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let inject = conflict_enabled_ref.load(Ordering::SeqCst);
                    if inject {
                        set_concurrent_run_in_db(
                            db,
                            &scope.agent_id,
                            &format!("run:continuous-conflict-{n}"),
                        )?;
                    }
                    let _ = attempt_tx.send(n);
                    Ok(())
                })),
            );

        tokio::time::pause();

        // Start Gen 1 (fails bootstrap -> starts single recovery coordinator task).
        let gen1 = seeded.host.default_runtime().await.unwrap();
        let gen1_err = gen1.wait_for_bootstrap().await.unwrap_err();
        assert!(describe_runtime_error(&gen1_err).retryable);
        assert_eq!(attempt_rx.recv().await, Some(1));
        drop(gen1);

        // Drive 4 consecutive recovery attempts across the backoff schedule
        // (test table: 10ms, 20ms, 50ms, 50ms capped) using Tokio's paused
        // virtual clock auto-advance.
        let expected_delays = [
            RUNTIME_RECOVERY_BACKOFF[0],
            RUNTIME_RECOVERY_BACKOFF[1],
            RUNTIME_RECOVERY_BACKOFF[2],
            *RUNTIME_RECOVERY_BACKOFF.last().unwrap(),
        ];
        let mut recorded_warnings = Vec::new();
        let mut prev_attempt_at = tokio::time::Instant::now();
        for (idx, expected_delay) in expected_delays.iter().enumerate() {
            let attempt_num = attempt_rx
                .recv()
                .await
                .expect("expected scheduled recovery rebuild attempt");
            let now = tokio::time::Instant::now();
            let elapsed = now.saturating_duration_since(prev_attempt_at);
            assert_eq!(attempt_num, idx + 2);
            assert!(
                elapsed >= *expected_delay,
                "attempt {} fired too early: elapsed={elapsed:?}, expected>={expected_delay:?}",
                idx + 1
            );
            if idx == expected_delays.len() - 1 {
                let cap = *RUNTIME_RECOVERY_BACKOFF.last().unwrap();
                assert!(
                    elapsed < cap * 2,
                    "backoff must stay capped at {cap:?}, got {elapsed:?}"
                );
            }
            let warn = warn_rx
                .recv()
                .await
                .expect("expected sanitized recovery bootstrap warning");
            recorded_warnings.push(warn);
            prev_attempt_at = tokio::time::Instant::now();
            assert_eq!(
                seeded.host.inner.runtimes.read().await.recovering.len(),
                1,
                "single recovery claim must be preserved across attempt {}",
                idx + 1
            );
        }

        assert_eq!(recorded_warnings.len(), 4);
        for (idx, warn) in recorded_warnings.iter().enumerate() {
            assert_eq!(
                warn.fields.get("agent_id").map(String::as_str),
                Some(seeded.agent_id.as_str())
            );
            assert_eq!(
                warn.fields
                    .get("generation")
                    .and_then(|v| v.parse::<u64>().ok()),
                Some((idx as u64) + 2),
                "warning generation mismatch: {warn:?}"
            );
            assert_eq!(
                warn.fields
                    .get("attempt")
                    .and_then(|v| v.parse::<usize>().ok()),
                Some(idx + 1),
                "warning attempt mismatch: {warn:?}"
            );
            assert_eq!(
                warn.fields.get("phase").map(String::as_str),
                Some("bootstrap")
            );
            assert_eq!(
                warn.fields.get("code").map(String::as_str),
                Some("revision_conflict")
            );
            assert_eq!(
                warn.fields.get("retryable").map(String::as_str),
                Some("true")
            );
            assert!(
                warn.fields.contains_key("error"),
                "warning missing sanitized error: {warn:?}"
            );
        }

        // Release conflict and trigger effective wake (notify_runtime_recovery)
        // so recovery wakes before the capped 50ms backoff delay elapses.
        let before_wake = hook_attempts.load(Ordering::SeqCst);
        let wake_at = tokio::time::Instant::now();
        conflict_enabled.store(false, Ordering::SeqCst);
        seeded.host.notify_runtime_recovery(&seeded.agent_id).await;
        let final_attempt = attempt_rx
            .recv()
            .await
            .expect("notify_runtime_recovery must wake recovery loop immediately");
        assert_eq!(final_attempt, before_wake + 1);
        let wake_elapsed = wake_at.elapsed();
        assert!(
            wake_elapsed < *RUNTIME_RECOVERY_BACKOFF.last().unwrap(),
            "effective wake must bypass capped backoff delay, got {wake_elapsed:?}"
        );

        let storage = seeded.host.agent_storage(&seeded.agent_id).unwrap();
        tokio::time::resume();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let recovered = storage
                .read_recent_events(128)
                .unwrap()
                .iter()
                .any(|e| e.kind == "runtime_loop_recovered");
            let claim_cleared = seeded
                .host
                .inner
                .runtimes
                .read()
                .await
                .recovering
                .is_empty();
            if recovered && claim_cleared {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for runtime_loop_recovered audit after wake"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let events = storage.read_recent_events(128).unwrap();
        let recovered = events
            .iter()
            .find(|e| e.kind == "runtime_loop_recovered")
            .expect("expected runtime_loop_recovered audit event after convergence");
        assert_eq!(recovered.data["failed_generation"].as_u64(), Some(1));
        assert_eq!(recovered.data["recovered_generation"].as_u64(), Some(6));
        assert_eq!(recovered.data["attempt"].as_u64(), Some(5));

        seeded.host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn continuous_bootstrap_conflict_honors_cancellation_and_generation_replacement() {
        // Sub-case A: Cancellation exits recovery cleanly and clears claim.
        {
            let seeded = seed_interrupted_dispatch_host(None).await;
            let hook_attempts = Arc::new(AtomicUsize::new(0));
            let hook_attempts_ref = hook_attempts.clone();
            seeded
                .host
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(
                    &seeded.agent_id,
                    Some(Arc::new(move |db, scope| {
                        let n = hook_attempts_ref.fetch_add(1, Ordering::SeqCst) + 1;
                        set_concurrent_run_in_db(
                            db,
                            &scope.agent_id,
                            &format!("run:cancel-conflict-{n}"),
                        )?;
                        Ok(())
                    })),
                );
            let gen1 = seeded.host.default_runtime().await.unwrap();
            assert!(gen1.wait_for_bootstrap().await.is_err());
            drop(gen1);

            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while !seeded
                .host
                .inner
                .runtimes
                .read()
                .await
                .recovering
                .contains_key(&seeded.agent_id)
            {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            seeded.host.shutdown_runtime_recovery_coordinator().await;
            let attempts_at_cancel = hook_attempts.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(120)).await;
            assert_eq!(
                hook_attempts.load(Ordering::SeqCst),
                attempts_at_cancel,
                "cancelled recovery coordinator must not spawn additional generations"
            );
            seeded.host.shutdown().await.unwrap();
        }

        // Sub-case B: External activation of a newer healthy generation retires
        // the pending recovery claim without overwriting the healthy generation.
        {
            let seeded = seed_interrupted_dispatch_host(None).await;
            let conflict_enabled = Arc::new(AtomicBool::new(true));
            let conflict_enabled_ref = conflict_enabled.clone();
            let hook_attempts = Arc::new(AtomicUsize::new(0));
            let hook_attempts_ref = hook_attempts.clone();
            seeded
                .host
                .set_bootstrap_inactive_queue_before_commit_hook_for_test(
                    &seeded.agent_id,
                    Some(Arc::new(move |db, scope| {
                        let n = hook_attempts_ref.fetch_add(1, Ordering::SeqCst) + 1;
                        if conflict_enabled_ref.load(Ordering::SeqCst) {
                            set_concurrent_run_in_db(
                                db,
                                &scope.agent_id,
                                &format!("run:gen-replace-conflict-{n}"),
                            )?;
                        }
                        Ok(())
                    })),
                );

            tokio::time::pause();
            let gen1 = seeded.host.default_runtime().await.unwrap();
            assert!(gen1.wait_for_bootstrap().await.is_err());
            drop(gen1);

            // Wait for recovery claim to park on backoff for generation 1.
            for _ in 0..50 {
                if seeded
                    .host
                    .inner
                    .runtimes
                    .read()
                    .await
                    .recovering
                    .contains_key(&seeded.agent_id)
                {
                    break;
                }
                tokio::task::yield_now().await;
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            assert!(seeded
                .host
                .inner
                .runtimes
                .read()
                .await
                .recovering
                .contains_key(&seeded.agent_id));

            // Clear conflict and explicitly activate a newer healthy generation.
            conflict_enabled.store(false, Ordering::SeqCst);
            let replaced = seeded
                .host
                .activate_agent(&seeded.agent_id, RuntimeActivationReason::OperatorControl)
                .await
                .unwrap();
            replaced.wait_for_bootstrap().await.unwrap();
            let replaced_gen = seeded
                .host
                .inner
                .runtimes
                .read()
                .await
                .agents
                .get(&seeded.agent_id)
                .expect("replaced generation registered")
                .generation;
            assert_eq!(replaced_gen, 2);

            // Wake recovery loop; it must see generation 2 is healthy and retire
            // its claim without replacing generation 2 or emitting runtime_loop_recovered.
            seeded.host.notify_runtime_recovery(&seeded.agent_id).await;
            for _ in 0..100 {
                if seeded.host.inner.runtimes.read().await.recovering.is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            assert!(seeded.host.inner.runtimes.read().await.recovering.is_empty());
            assert_eq!(
                seeded
                    .host
                    .inner
                    .runtimes
                    .read()
                    .await
                    .agents
                    .get(&seeded.agent_id)
                    .unwrap()
                    .generation,
                replaced_gen
            );
            let events = seeded
                .host
                .agent_storage(&seeded.agent_id)
                .unwrap()
                .read_recent_events(64)
                .unwrap();
            assert!(
                events.iter().all(|e| e.kind != "runtime_loop_recovered"),
                "generation replacement by operator activation must not emit automatic recovery audit"
            );

            tokio::time::resume();
            seeded.host.shutdown().await.unwrap();
        }
    }
}
