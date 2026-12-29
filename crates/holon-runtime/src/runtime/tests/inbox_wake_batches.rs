use super::super::*;
use super::support::*;
use crate::types::InboxWakeBatch;
use holon_inbox::{
    BatchProgress, BindingScope, DueWake, InboxConfig, InboxStore, IncomingEvent,
    McpSubscriptionOptions, NotifyPolicy, Receipt, WakeClass,
};

pub(super) fn inbox_host_config(home: &tempfile::TempDir) -> crate::config::AppConfig {
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config =
        crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    config
}

async fn enqueue_input(runtime: &RuntimeHandle, priority: Priority) -> String {
    runtime
        .enqueue(MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            priority,
            MessageBody::Text {
                text: "hello".into(),
            },
        ))
        .await
        .unwrap()
        .id
}

async fn dispatch(runtime: &RuntimeHandle) -> MessageEnvelope {
    let scheduler_executor::RunLoopPoll::Message(scheduled) =
        scheduler_executor::SchedulerDecisionExecutor::new(runtime)
            .poll()
            .await
            .unwrap()
    else {
        panic!("expected a runnable input");
    };
    let message = scheduled.message.clone();
    Box::pin(super::input_consumption_p1::process_scheduled(
        runtime, scheduled,
    ))
    .await;
    message
}

fn assert_inbox_dispatch(runtime: &RuntimeHandle, message: &MessageEnvelope, through: u64) {
    assert_eq!(message.kind, MessageKind::SystemTick);
    assert_eq!(message.priority, Priority::Next);
    assert!(message.work_item_id.is_none());
    let events = runtime.all_events().unwrap();
    let mut emitted = events.iter().filter(|event| {
        event.kind == "system_tick_emitted" && event.data["inbox_batch"]["through"] == through
    });
    let evidence = &emitted.next().unwrap().data;
    assert_eq!(evidence["message_id"], message.id);
    assert_eq!(
        evidence["wake_hint"],
        message.metadata.as_ref().unwrap()["wake_hint"]
    );
    assert!(emitted.next().is_none());
}

#[tokio::test]
async fn inbox_wake_normal_backlog() {
    let mut f = Fixture::new().await;
    f.append("ready before restart", WakeClass::Immediate);
    let runtime = f.recover(None);
    let first = enqueue_input(&runtime, Priority::Normal).await;
    enqueue_input(&runtime, Priority::Normal).await;
    let mut selected = dispatch(&runtime).await;
    if selected.id == first {
        enqueue_input(&runtime, Priority::Normal).await;
        selected = dispatch(&runtime).await;
    }
    assert_inbox_dispatch(&runtime, &selected, 1);
}

#[tokio::test]
async fn inbox_wake_preserves_priority_and_coalesces_behind_queued_tick() {
    let mut f = Fixture::new().await;
    f.append("first", WakeClass::Immediate);
    let ordinary = PendingWakeHint {
        reason: "independent".into(),
        description: None,
        source: None,
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: f.clock.now(),
    };
    let runtime = f.recover(Some(ordinary.clone()));
    let normal = enqueue_input(&runtime, Priority::Normal).await;
    let next = enqueue_input(&runtime, Priority::Next).await;
    let interject = enqueue_input(&runtime, Priority::Interject).await;
    assert_eq!(dispatch(&runtime).await.id, interject);
    assert_eq!(ticks(&runtime).len(), 1);
    f.append("second", WakeClass::Immediate);
    let (wake, batch) = f.due();
    runtime.submit_inbox_wake("default", batch).await.unwrap();
    f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
    assert_eq!(dispatch(&runtime).await.id, next);
    assert_eq!(ticks(&runtime).len(), 1);
    assert_inbox_dispatch(&runtime, &dispatch(&runtime).await, 1);
    let state = runtime.storage().read_agent().unwrap().unwrap();
    assert_eq!(state.pending_inbox_wake().unwrap().through, 2);
    assert_eq!(state.pending_wake_hint, Some(ordinary));
    assert_eq!(dispatch(&runtime).await.id, normal);
    assert_inbox_dispatch(&runtime, &dispatch(&runtime).await, 2);
}

#[tokio::test]
async fn inbox_wake_shutdown_and_waiting_reply_admission() {
    let mut f = Fixture::new().await;
    f.append("ready", WakeClass::Immediate);
    let runtime = f.recover(None);
    let reply = enqueue_input(&runtime, Priority::Normal).await;
    let mut waiting = scheduler_executor::WaitingReplyQueue::default();
    waiting.ids.insert(reply);
    runtime
        .inner
        .shutdown_requested
        .store(true, Ordering::SeqCst);
    assert!(!runtime.emit_inbox_before_selection(&waiting).await.unwrap());
    assert!(ticks(&runtime).is_empty());
    runtime
        .inner
        .shutdown_requested
        .store(false, Ordering::SeqCst);
    assert!(runtime.emit_pending_inbox_wake(&waiting).await.unwrap());
    assert_inbox_dispatch(&runtime, &dispatch(&runtime).await, 1);
}

#[tokio::test]
async fn inbox_wake_dispatches_after_repeated_refresh_races() {
    let mut f = Fixture::new().await;
    let runtime = f.runtime();
    enqueue_input(&runtime, Priority::Normal).await;
    f.append("first", WakeClass::Immediate);
    let (wake, first) = f.due();
    runtime.submit_inbox_wake("default", first).await.unwrap();
    f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();

    for through in 2..=3 {
        enqueue_input(&runtime, Priority::Normal).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let paused = inbox_wake::REFRESH_BARRIER.scope(barrier.clone(), dispatch(&runtime));
        let extend = async {
            barrier.wait().await;
            f.append(&format!("event {through}"), WakeClass::Immediate);
            let (wake, batch) = f.due();
            runtime.submit_inbox_wake("default", batch).await.unwrap();
            f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
            barrier.wait().await;
        };
        let (message, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(paused, extend)
        })
        .await
        .unwrap();
        assert_eq!(message.priority, Priority::Normal);
        let state = runtime.storage().read_agent().unwrap().unwrap();
        let pending = state.pending_inbox_wake().unwrap();
        assert_eq!(
            (pending.after, pending.through, pending.attempts),
            (0, through, 0)
        );
    }
    assert_inbox_dispatch(&runtime, &dispatch(&runtime).await, 3);
    let state = runtime.storage().read_agent().unwrap().unwrap();
    assert_eq!(state.inbox_wake.unwrap().after, 3);
}

#[tokio::test]
async fn inbox_wake_bidirectional_fairness() {
    let mut f = Fixture::new().await;
    let runtime = f.runtime();
    enqueue_input(&runtime, Priority::Normal).await;
    let mut previous = None;
    for position in 1..=8 {
        enqueue_input(&runtime, Priority::Normal).await;
        f.append(&format!("event {position}"), WakeClass::Immediate);
        let (wake, batch) = f.due();
        assert_eq!(
            runtime.submit_inbox_wake("default", batch).await.unwrap(),
            WakeDisposition::Coalesced
        );
        f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
        let message = dispatch(&runtime).await;
        let inbox = message.kind == MessageKind::SystemTick;
        if inbox {
            assert_inbox_dispatch(&runtime, &message, position);
        } else {
            assert_eq!(message.priority, Priority::Normal);
        }
        assert_ne!(previous, Some(inbox), "dispatch {position}");
        previous = Some(inbox);
    }
}

struct Fixture {
    host: crate::host::RuntimeHost,
    ledger: InboxStore,
    path: PathBuf,
    clock: Arc<clock::TestClock>,
    scope: BindingScope<'static>,
    dir: tempfile::TempDir,
    workspace: tempfile::TempDir,
    _home: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let home = tempdir().unwrap();
        let config = inbox_host_config(&home);
        let path = config.runtime_db_path().with_file_name("inbox.db");
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            Arc::new(StubProvider::new("unused")),
        )
        .unwrap();
        host.mount_inbox().await.unwrap();
        let clock = Arc::new(clock::TestClock::new(Utc::now()));
        let mut ledger = InboxStore::open(&path, InboxConfig::default()).unwrap();
        let subscription = ledger
            .ensure_mcp_subscription_binding(
                "default",
                "fixture",
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: serde_json::json!({}),
                },
                clock.now(),
            )
            .unwrap();
        let scope = BindingScope {
            owner_agent_id: "default",
            binding_id: "fixture",
            generation: subscription.binding.generation,
        };
        ledger
            .activate_and_ingest_batch(scope, &[], BatchProgress::default(), clock.now())
            .unwrap();
        let dir = tempdir().unwrap();
        super::register_recovered_agent_fixture(
            &AppStorage::new_for_test(dir.path()).unwrap(),
            "default",
        );
        Self {
            host,
            ledger,
            path,
            clock,
            scope,
            dir,
            workspace: tempdir().unwrap(),
            _home: home,
        }
    }

    fn runtime(&self) -> RuntimeHandle {
        RuntimeHandle::new_test_runtime(
            "default",
            self.dir.path().to_path_buf(),
            self.workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            context_config(),
            self.clock.clone(),
            None,
            Some(self.host.bridge()),
        )
        .unwrap()
    }

    fn append(&mut self, summary: &str, class: WakeClass) -> String {
        let now = self.clock.now();
        let receipt = self
            .ledger
            .ingest(
                self.scope,
                IncomingEvent {
                    external_event_id: Some(summary),
                    business_keys: Default::default(),
                    source: "mcp:fixture",
                    event_name: "fixture.changed",
                    subject: None,
                    group_key: Some("example"),
                    wake_class: class,
                    summary,
                    provenance: &serde_json::Value::Null,
                    occurred_at: now,
                    payload: None,
                },
                now,
            )
            .unwrap();
        let Receipt::Inserted(entry) = receipt else {
            panic!("expected insert")
        };
        entry.entry_id
    }

    fn due(&self) -> (DueWake, InboxWakeBatch) {
        let now = self.clock.now();
        let [wake]: [DueWake; 1] = self
            .ledger
            .list_due_agent_wakes(now)
            .unwrap()
            .try_into()
            .unwrap();
        let batch = InboxWakeBatch {
            instance: wake.instance.clone(),
            after: wake.after_position,
            through: wake.through_position,
            accepted_at: now,
            attempts: 0,
            retry_at: None,
        };
        (wake, batch)
    }

    fn recover(&mut self, ordinary: Option<PendingWakeHint>) -> RuntimeHandle {
        let (wake, batch) = self.due();
        let mut agent = AgentState::new("default");
        agent.status = AgentStatus::Asleep;
        agent.inbox_wake = Some(Box::new(batch));
        agent.pending_wake_hint = ordinary;
        AppStorage::new_for_test(self.dir.path())
            .unwrap()
            .write_agent_for_fixture(&agent)
            .unwrap();
        self.ledger
            .discharge_batch(&wake, self.clock.now())
            .unwrap();
        self.runtime()
    }
}

fn ticks(runtime: &RuntimeHandle) -> Vec<MessageEnvelope> {
    runtime
        .all_messages()
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == MessageKind::SystemTick)
        .collect()
}

#[tokio::test]
async fn inbox_immediate_refresh_racing_newer_admission_keeps_old_trigger() {
    let mut f = Fixture::new().await;
    let runtime = f.runtime();
    f.append("first", WakeClass::Immediate);
    let (wake, first) = f.due();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let paused = inbox_wake::REFRESH_BARRIER.scope(
        barrier.clone(),
        runtime.submit_inbox_wake("default", first.clone()),
    );
    let merge = async {
        barrier.wait().await;
        f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
        let id = f.append("second", WakeClass::Immediate);
        let (wake, second) = f.due();
        assert_eq!(second.after, 1);
        assert_eq!(
            f.ledger.ack_ids("default", &[&id], f.clock.now()).unwrap(),
            1
        );
        runtime.submit_inbox_wake("default", second).await.unwrap();
        f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
        barrier.wait().await;
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(paused, merge)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap(), WakeDisposition::Triggered);
    runtime.submit_inbox_wake("default", first).await.unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    let messages = ticks(&runtime);
    assert_eq!(messages.len(), 1);
    let hint = &messages[0].metadata.as_ref().unwrap()["wake_hint"];
    assert!(hint["reason"]
        .as_str()
        .unwrap()
        .contains("1 unread through position 2"));
    assert!(hint["body"].to_string().contains("first"));
    assert!(!hint["body"].to_string().contains("second"));
    assert_eq!(
        f.ledger
            .agent_status("default")
            .unwrap()
            .discharged_position,
        2
    );
}

#[tokio::test]
async fn inbox_recovery_uses_accepted_head_and_does_not_repeat() {
    let mut f = Fixture::new().await;
    f.append("one", WakeClass::Immediate);
    f.append("two", WakeClass::RecordOnly);
    f.append("hidden", WakeClass::Immediate);
    rusqlite::Connection::open(&f.path)
        .unwrap()
        .execute(
            "UPDATE inbox_entries SET wake_filter_suppressed=1 WHERE position=3",
            [],
        )
        .unwrap();
    let runtime = f.recover(None);
    f.append("outside", WakeClass::Immediate);
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    let messages = ticks(&runtime);
    assert_eq!(messages.len(), 1);
    let hint = &messages[0].metadata.as_ref().unwrap()["wake_hint"];
    assert!(hint["reason"]
        .as_str()
        .unwrap()
        .contains("2 unread through position 3"));
    let body = hint["body"].to_string();
    assert!(body.contains("×2") && body.contains("two"));
    assert!(!body.contains("outside") && !body.contains("hidden"));
    let (wake, _) = f.due();
    assert_eq!((wake.after_position, wake.through_position), (3, 4));
    assert_eq!(
        runtime
            .all_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == "system_tick_emitted")
            .count(),
        1
    );
}

#[tokio::test]
async fn inbox_previous_unread_cannot_trigger_an_acknowledged_batch() {
    let mut f = Fixture::new().await;
    f.append("old", WakeClass::Immediate);
    let runtime = f.recover(None);
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    assert_eq!(ticks(&runtime).len(), 1);
    let id = f.append("new", WakeClass::Immediate);
    let (wake, batch) = f.due();
    assert_eq!((batch.after, batch.through), (1, 2));
    assert_eq!(
        f.ledger.ack_ids("default", &[&id], f.clock.now()).unwrap(),
        1
    );
    runtime
        .submit_inbox_wake("default", batch.clone())
        .await
        .unwrap();
    f.ledger.discharge_batch(&wake, f.clock.now()).unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    runtime.submit_inbox_wake("default", batch).await.unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    let status = f.ledger.agent_status("default").unwrap();
    assert_eq!((status.unread_count, status.discharged_position), (1, 2));
    assert_eq!(ticks(&runtime).len(), 1);
    assert_eq!(
        runtime
            .all_events()
            .unwrap()
            .iter()
            .filter(|event| event.kind == "wake_hint_dropped_stale")
            .count(),
        1
    );
}

#[tokio::test]
async fn inbox_settlement_and_audit_survive_or_roll_back_together() {
    for (legacy, kind) in [
        (false, "wake_hint_dropped_stale"),
        (true, "wake_hint_legacy_unproven"),
    ] {
        let mut f = Fixture::new().await;
        if legacy {
            f.append("unknown", WakeClass::Immediate);
            rusqlite::Connection::open(&f.path)
                .unwrap()
                .execute(
                    "UPDATE inbox_entries SET wake_eligible=NULL WHERE position=1",
                    [],
                )
                .unwrap();
        }
        let last = f.append("acked", WakeClass::Immediate);
        let runtime = f.recover(None);
        assert_eq!(
            f.ledger
                .ack_ids("default", &[&last], f.clock.now())
                .unwrap(),
            1
        );
        let persisted = || runtime.storage().read_agent().unwrap().unwrap();
        let audits = || {
            runtime
                .all_events()
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == kind)
                .collect::<Vec<_>>()
        };
        let original = persisted();
        assert!(original.pending_inbox_wake().is_some());
        runtime.inject_next_transition_fault(TransitionFaultPoint::AfterAuditWrites);
        runtime
            .emit_recovered_pending_wake_hint()
            .await
            .unwrap_err();
        assert_eq!(
            persisted().pending_inbox_wake(),
            original.pending_inbox_wake()
        );
        assert!(audits().is_empty());
        runtime.emit_recovered_pending_wake_hint().await.unwrap();
        runtime.emit_recovered_pending_wake_hint().await.unwrap();
        assert!(persisted().pending_inbox_wake().is_none());
        let events = audits();
        assert_eq!(events.len(), 1);
        if legacy {
            assert_eq!(events[0].data["first_unproven_position"], 1);
            assert_eq!(f.ledger.agent_status("default").unwrap().unread_count, 1);
        }
        assert!(ticks(&runtime).is_empty());
    }
}

#[tokio::test]
async fn inbox_read_failure_retries_only_after_backoff() {
    let mut f = Fixture::new().await;
    f.append("visible", WakeClass::Immediate);
    let runtime = f.recover(None);
    let conn = rusqlite::Connection::open(&f.path).unwrap();
    conn.execute_batch("ALTER TABLE inbox_entries RENAME COLUMN wake_eligible TO offline")
        .unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    let state = runtime.agent_state().await.unwrap();
    let retry = state.pending_inbox_wake().unwrap().retry_at.unwrap();
    assert!(retry > f.clock.now());
    conn.execute_batch("ALTER TABLE inbox_entries RENAME COLUMN offline TO wake_eligible")
        .unwrap();
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    assert!(ticks(&runtime).is_empty());
    assert_eq!(
        runtime
            .all_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == "wake_hint_refresh_deferred")
            .count(),
        1
    );
    f.clock.advance((retry - f.clock.now()).to_std().unwrap());
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    assert_eq!(ticks(&runtime).len(), 1);
    assert!(runtime
        .agent_state()
        .await
        .unwrap()
        .pending_inbox_wake()
        .is_none());
}

#[tokio::test]
async fn inbox_stale_batch_preserves_ordinary_legacy_signal_without_granting_ledger_access() {
    let mut f = Fixture::new().await;
    f.append("acknowledged", WakeClass::Immediate);
    let ordinary = PendingWakeHint {
        reason: "independent signal".into(),
        description: None,
        source: Some("inbox_wake_bridge".into()),
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: f.clock.now(),
    };
    let mut legacy = AgentState::new("default");
    legacy.pending_wake_hint = Some(ordinary);
    let json = serde_json::to_value(&legacy).unwrap();
    assert!(json.get("inbox_wake").is_none());
    let old: AgentState = serde_json::from_value(json).unwrap();
    assert!(old.pending_inbox_wake().is_none());
    let runtime = f.recover(old.pending_wake_hint);
    assert_eq!(
        f.ledger.ack_through("default", 1, f.clock.now()).unwrap(),
        1
    );
    runtime.emit_recovered_pending_wake_hint().await.unwrap();
    let messages = ticks(&runtime);
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].metadata.as_ref().unwrap()["wake_hint"]["reason"],
        "independent signal"
    );
    assert_eq!(
        runtime
            .all_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == "wake_hint_dropped_stale")
            .count(),
        1
    );
}
