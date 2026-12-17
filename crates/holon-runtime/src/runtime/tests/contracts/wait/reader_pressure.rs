use super::*;
use crate::runtime::{tasks::ReplyReconciliation, AgentMessageDeliveryService, RuntimeHandle};
use crate::types::{AgentMessageCallerContext, AgentMessagePrincipalKind, AgentMessageSendRequest};
use std::future::Future;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const PLACEHOLDER_ACQUIRE_BUDGET: Duration = Duration::from_secs(5);
const PLACEHOLDER_HOLD_TIMEOUT: Duration = Duration::from_secs(5);
const YIELD_READER_BUDGET: Duration = Duration::from_secs(5);
const TIMEOUT_READER_BUDGET: Duration = Duration::from_millis(100);

#[tokio::test]
async fn wait_for_futures_keep_preparation_off_the_callers_stack() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let preparation = runtime.prepare_wait_for_outcome(
        "default",
        None,
        WaitForWakeKind::System,
        None,
        "bounded preparation future".into(),
        None,
    );
    let registration = runtime.register_wait_for_outcome(
        "default",
        None,
        WaitForWakeKind::System,
        None,
        "bounded registration future".into(),
        None,
    );
    let identified_preparation = runtime.prepare_wait_for_outcome_with_id(
        "default",
        None,
        WaitForWakeKind::System,
        None,
        "bounded identified preparation future".into(),
        None,
        None,
    );
    // These futures are embedded in callers that also run provider callbacks.
    // Leave the default test-thread stack available for those nested calls.
    for (name, bytes) in [
        ("preparation", std::mem::size_of_val(&preparation)),
        ("registration", std::mem::size_of_val(&registration)),
        (
            "identified preparation",
            std::mem::size_of_val(&identified_preparation),
        ),
    ] {
        assert!(bytes <= 16 * 1024, "{name} future uses {bytes} stack bytes");
    }
}

struct OccupiedReaders {
    releases: Option<Arc<Mutex<Vec<mpsc::Sender<()>>>>>,
    readers: Vec<std::thread::JoinHandle<anyhow::Result<()>>>,
}

impl Default for OccupiedReaders {
    fn default() -> Self {
        Self {
            releases: Some(Arc::new(Mutex::new(Vec::new()))),
            readers: Vec::new(),
        }
    }
}

impl OccupiedReaders {
    fn push_release(&self, tx: mpsc::Sender<()>) {
        self.releases
            .as_ref()
            .expect("occupied reader releases present")
            .lock()
            .expect("reader release lock")
            .push(tx);
    }

    fn spawn_release(mut self, release_after: Duration) -> ReleasedReaders {
        let releases = self
            .releases
            .take()
            .expect("occupied reader releases present");
        let release_handle = Arc::clone(&releases);
        let readers = std::mem::take(&mut self.readers);
        let release = tokio::spawn(async move {
            tokio::time::sleep(release_after).await;
            release_senders(&release_handle);
        });
        ReleasedReaders {
            releases,
            release: Some(release),
            readers,
        }
    }
}

impl Drop for OccupiedReaders {
    fn drop(&mut self) {
        if let Some(releases) = self.releases.take() {
            release_senders(&releases);
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

struct ReleasedReaders {
    releases: Arc<Mutex<Vec<mpsc::Sender<()>>>>,
    release: Option<tokio::task::JoinHandle<()>>,
    readers: Vec<std::thread::JoinHandle<anyhow::Result<()>>>,
}

impl ReleasedReaders {
    async fn finish(mut self) {
        if let Some(release) = self.release.take() {
            release.await.expect("release readers");
        }
        release_senders(&self.releases);
        for reader in self.readers.drain(..) {
            reader.join().expect("reader thread").expect("reader lease");
        }
    }
}

impl Drop for ReleasedReaders {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release.abort();
        }
        release_senders(&self.releases);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

fn release_senders(releases: &Mutex<Vec<mpsc::Sender<()>>>) {
    if let Ok(mut guard) = releases.lock() {
        for release in guard.drain(..) {
            let _ = release.send(());
        }
    }
}

fn hold_reader_slot(
    db: &crate::runtime_db::RuntimeDb,
    acquire_budget: Duration,
    started_tx: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    release_rx: mpsc::Receiver<()>,
) -> anyhow::Result<()> {
    let mut started_tx = Some(started_tx);
    let deadline = Instant::now() + acquire_budget;
    loop {
        let result = db.with_read(|_| {
            if let Some(tx) = started_tx.take() {
                let _ = tx.send(Ok(()));
            }
            release_rx.recv_timeout(PLACEHOLDER_HOLD_TIMEOUT)?;
            Ok(())
        });
        match result {
            Ok(()) => return Ok(()),
            Err(error)
                if started_tx.is_some()
                    && crate::runtime_db::is_reader_checkout_pressure(&error)
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => {
                if let Some(tx) = started_tx.take() {
                    let _ = tx.send(Err(error));
                    return Ok(());
                }
                return Err(error);
            }
        }
    }
}

async fn occupy_reader_slots(
    db: &crate::runtime_db::RuntimeDb,
    count: u32,
    acquire_budget: Duration,
) -> anyhow::Result<OccupiedReaders> {
    let mut occupied = OccupiedReaders::default();
    for slot in 0..count {
        let db = db.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        occupied.push_release(release_tx);
        occupied.readers.push(std::thread::spawn(move || {
            hold_reader_slot(&db, acquire_budget, started_tx, release_rx)
        }));
        let acquired = started_rx.await.map_err(|error| {
            anyhow::anyhow!(
                "reader placeholder slot {slot}/{count} exited before reporting acquisition result: {error}"
            )
        })?;
        if let Err(error) = acquired {
            return Err(error.context(format!(
                "reader placeholder slot {slot}/{count} failed to acquire reader lease"
            )));
        }
    }
    Ok(occupied)
}

async fn under_reader_pressure<T>(
    runtime: &RuntimeHandle,
    release_after: Duration,
    read: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let capacity = runtime.runtime_db().reader_pool_stats_for_tests().capacity;
    // Occupy all ordinary reader slots without holding the writer.
    let occupied = occupy_reader_slots(runtime.runtime_db(), capacity, PLACEHOLDER_ACQUIRE_BUDGET)
        .await
        .unwrap_or_else(|error| panic!("reader pressure preparation failed: {error:#}"));
    let released = occupied.spawn_release(release_after);
    let result = read.await;
    released.finish().await;
    result
}

#[tokio::test(flavor = "current_thread")]
async fn reader_pressure_preparation_surfaces_checkout_timeout_instead_of_recv_error() {
    let dir = tempdir().expect("create reader pressure db dir");
    let mut db = crate::runtime_db::RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )
    .expect("open runtime db");
    db.configure_reader_pool_for_tests(2, Duration::from_millis(25))
        .expect("configure reader pool");
    let capacity = db.reader_pool_stats_for_tests().capacity;
    let _occupied = occupy_reader_slots(&db, capacity, PLACEHOLDER_ACQUIRE_BUDGET)
        .await
        .expect("occupy all reader slots");

    let error = occupy_reader_slots(&db, 1, Duration::ZERO)
        .await
        .err()
        .expect("acquiring an extra slot while pool is full must fail");
    assert!(
        crate::runtime_db::is_reader_checkout_pressure(&error),
        "expected reader checkout pressure error, got: {error:#}"
    );
    assert!(
        !format!("{error:#}").contains("RecvError"),
        "preparation error must not be masked by RecvError: {error:#}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn task_read_facades_yield_until_reader_capacity_is_released() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item("reader pressure task".into(), None, None, Vec::new())
        .await
        .unwrap();
    let task = running_task("reader-pressure-task", &owner.id, harness.now());
    runtime
        .persist_task_transition(&task, "task_created")
        .await
        .unwrap();
    let release_after = Duration::from_millis(10);

    assert_eq!(
        under_reader_pressure(runtime, release_after, runtime.task_record(&task.id))
            .await
            .unwrap(),
        Some(task.clone())
    );
    assert_eq!(
        under_reader_pressure(runtime, release_after, runtime.latest_task_records())
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        under_reader_pressure(
            runtime,
            release_after,
            runtime.latest_task_list_entries_for_agent("default", 1),
        )
        .await
        .unwrap()
        .len(),
        1
    );
    let output = under_reader_pressure(
        runtime,
        release_after,
        runtime.task_output(&task.id, false, 0),
    )
    .await
    .unwrap();
    assert_eq!(output.retrieval_status, TaskOutputRetrievalStatus::NotReady);
}

#[tokio::test(flavor = "current_thread")]
async fn reply_reconciliation_yields_and_reader_timeout_preserves_pending_task() {
    let harness = LifecycleHarness::new_with_reader_budget(TIMEOUT_READER_BUDGET);
    let runtime = harness.runtime();
    let owner = runtime
        .create_work_item("reader pressure reply".into(), None, None, Vec::new())
        .await
        .unwrap();
    let mut prepared = AgentMessageDeliveryService::prepare(
        AgentMessageSendRequest {
            target_agent_id: "default".into(),
            content: MessageBody::Text {
                text: "reader pressure reply".into(),
            },
            client_idempotency_key: "reader-pressure-reply".into(),
            correlation_id: None,
            causation_id: None,
            requested_priority: Some(Priority::Normal),
            forward: false,
            reply_context_id: None,
        },
        AgentMessageCallerContext {
            caller_principal: "agent:reader-pressure-peer".into(),
            caller_agent_id: Some("reader-pressure-peer".into()),
            principal_kind: AgentMessagePrincipalKind::PeerAgent,
            route: "agent_message".into(),
            origin: MessageOrigin::System {
                subsystem: "agent_message".into(),
            },
            authority_class: AuthorityClass::RuntimeInstruction,
            delivery_surface: MessageDeliverySurface::RuntimeSystem,
            admission_context: AdmissionContext::RuntimeOwned,
            current_turn_id: None,
            current_task_id: None,
            current_work_item_id: None,
            inherited_routing_context: None,
            routing_activation_id: None,
        },
    )
    .unwrap();
    prepared.message.created_at = harness.now();
    prepared.message.work_item_id = Some(owner.id.clone());
    let receipt = runtime
        .agent_message_delivery_service()
        .deliver(&prepared)
        .await
        .unwrap();
    let mut task = running_task("reader-pressure-reply", &owner.id, harness.now());
    task.kind = TaskKind::AgentMessageWait;
    task.recovery = Some(TaskRecoverySpec::AgentMessageWait {
        summary: "reader pressure reply".into(),
        message: "await peer".into(),
        target_agent_id: "reader-pressure-peer".into(),
        authority_class: AuthorityClass::RuntimeInstruction,
        delivery_id: Some("reader-pressure-request".into()),
        after_delivery_rowid: Some(0),
        reply_deadline_at: None,
        requester_incarnation: None,
    });
    task.detail = Some(serde_json::json!({
        "rejoin_obligation_id": task.id,
        "rejoin_generation": 1,
        "parent_turn_id": "reader-pressure-parent",
    }));
    runtime
        .persist_task_transition(&task, "task_created")
        .await
        .unwrap();
    // Equal timestamps leave task_id order: settle the reply before this receipt fence.
    let mut pending_receipt = task.clone();
    pending_receipt.id = format!("{}-z-receipt", task.id);
    pending_receipt.detail = None;
    let Some(TaskRecoverySpec::AgentMessageWait {
        after_delivery_rowid,
        ..
    }) = pending_receipt.recovery.as_mut()
    else {
        unreachable!();
    };
    *after_delivery_rowid = None;
    runtime
        .persist_task_transition(&pending_receipt, "task_created")
        .await
        .unwrap();

    let before = harness.snapshot();
    let error = under_reader_pressure(
        runtime,
        Duration::from_millis(500),
        runtime.reconcile_agent_message_reply(&prepared.message),
    )
    .await
    .err()
    .expect("reader acquisition must time out");
    assert!(error
        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
        .is_some());
    harness.assert_unchanged(&before);

    let outcome = under_reader_pressure(
        runtime,
        Duration::from_millis(10),
        runtime.reconcile_agent_message_reply(&prepared.message),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ReplyReconciliation::WaitingForReceipt));
    let completed = runtime.task_record(&task.id).await.unwrap().unwrap();
    assert_eq!(completed.status, TaskStatus::Completed);
    let detail = completed.detail.unwrap();
    assert_eq!(detail["message_id"], prepared.message.id);
    assert_eq!(detail["response_delivery_id"], receipt.delivery_id);
    assert_eq!(
        runtime
            .task_record(&pending_receipt.id)
            .await
            .unwrap()
            .unwrap(),
        pending_receipt
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wait_preparation_yields_and_reader_timeout_preserves_durable_state() {
    let mut harness = LifecycleHarness::new_with_reader_budget(YIELD_READER_BUDGET);
    let owner = harness
        .runtime()
        .create_work_item("reader pressure wait".into(), None, None, Vec::new())
        .await
        .unwrap();
    let task = running_task("reader-pressure-wait", &owner.id, harness.now());
    harness
        .runtime()
        .persist_task_transition(&task, "task_created")
        .await
        .unwrap();
    let before = harness.snapshot();
    for wake in [WaitForWakeKind::System, WaitForWakeKind::External] {
        under_reader_pressure(
            harness.runtime(),
            Duration::from_millis(10),
            harness.runtime().prepare_wait_for_outcome(
                "default",
                Some(owner.id.clone()),
                wake,
                None,
                "reader capacity will return".into(),
                None,
            ),
        )
        .await
        .unwrap();
        harness.assert_unchanged(&before);
    }
    harness.restart_with_reader_budget(Some(TIMEOUT_READER_BUDGET));
    let error = under_reader_pressure(
        harness.runtime(),
        Duration::from_millis(500),
        harness.runtime().prepare_wait_for_outcome(
            "default",
            Some(owner.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(task.id.clone()),
            "do not settle on reader timeout".into(),
            None,
        ),
    )
    .await
    .err()
    .expect("reader acquisition must time out");
    assert!(error
        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
        .is_some());
    harness.assert_unchanged(&before);

    harness.restart_with_reader_budget(Some(YIELD_READER_BUDGET));
    let result = late_task_result_message(&task.id, &owner.id);
    let terminal = terminal_task_with_result(&task, &result, harness.now());
    persist_unqueued_terminal_result(&harness, &terminal, &result).await;
    let before = harness.snapshot();
    under_reader_pressure(
        harness.runtime(),
        Duration::from_millis(10),
        harness.runtime().prepare_wait_for_outcome(
            "default",
            Some(owner.id.clone()),
            WaitForWakeKind::TaskResult,
            Some(task.id.clone()),
            "prepare the exact terminal result after capacity returns".into(),
            None,
        ),
    )
    .await
    .unwrap();
    harness.assert_unchanged(&before);
}
