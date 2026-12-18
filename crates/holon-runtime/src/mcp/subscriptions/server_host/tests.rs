//! Comprehensive unit and runtime-integrated tests for `#5582`:
//! delivery mode negotiation, persisted recovery, `McpServerHost` reuse and
//! security-boundary isolation, bounded per-stream backpressure/overflow,
//! revocation/rotation/generation fencing, and crash/restart recovery.

use super::*;
use crate::{
    config::AppConfig,
    mcp::{
        credentials::credential_profile_fingerprint, diagnosis, McpDeliveryPreference,
        McpSubscriptionAddRequest,
    },
    provider::StubProvider,
};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use holon_config::{
    credential_store_path, persisted_config_path, save_credential_store_at,
    ConnectorBindingConfigFile, ConnectorConfigFile, ConnectorInstanceConfigFile,
    ConnectorTransportConfigFile, CredentialProfileFile, CredentialStoreFile,
    McpDeliveryCapability, McpEventBindingConfigFile,
};
use holon_inbox::{
    mcp_subscription_binding_id, BindingStatus, BindingStopReason, InboxBinding,
    McpSubscriptionOptions, NotifyPolicy, ReadQuery,
};
use serde_json::{json, Map, Value};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tempfile::{tempdir, TempDir};
use tokio::{
    net::TcpListener,
    sync::{mpsc, Notify},
};
use uxc_mcp::{
    EventDescriptor, EventItem, EventStreamMessage, ListEventsParams, ListEventsResult,
    PollEventsParams, PollEventsResult, StreamEventsParams,
};

const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";

// ---------------------------------------------------------------------------
// Controlled multi-stream test double (simulating uxc#517 multiplexed handles)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum FakeStreamFrame {
    Msg(EventStreamMessage),
    Err(StreamReadError),
    Eof,
}

#[derive(Debug, Clone)]
struct OpenedStreamRecord {
    conn_id: usize,
    stream_id: usize,
    name: String,
    arguments: Map<String, Value>,
    cursor: Option<String>,
}

struct FakeStreamControl {
    tx: mpsc::UnboundedSender<FakeStreamFrame>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
struct RecordedPollCall {
    conn_id: usize,
    name: String,
    arguments: Map<String, Value>,
    cursor: Option<String>,
}

struct PollBarrier {
    target_event: String,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    armed: AtomicBool,
}

struct FakeServerState {
    descriptors: Vec<EventDescriptor>,
    events_capable: bool,
    connect_delay: Duration,
    connect_count: usize,
    close_count: usize,
    next_stream_id: usize,
    opened_streams: Vec<OpenedStreamRecord>,
    stream_controls: HashMap<usize, FakeStreamControl>,
    /// Optional per-call `open_stream` override errors (FIFO).
    next_open_errors: VecDeque<EventTransportError>,
    /// Recorded `events/poll` calls.
    poll_calls: Vec<RecordedPollCall>,
    /// Scripted `events/poll` responses (FIFO); falls back to a default page if empty.
    poll_responses: VecDeque<Result<PollEventsResult, PollTransportError>>,
    /// Optional barrier pausing an in-flight `events/poll` before returning.
    poll_barrier: Option<Arc<PollBarrier>>,
    /// Notify whenever `opened_streams`, `poll_calls`, or `close_count` changes.
    changed: Arc<Notify>,
}

impl FakeServerState {
    fn new(descriptors: Vec<EventDescriptor>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            descriptors,
            events_capable: true,
            connect_delay: Duration::ZERO,
            connect_count: 0,
            close_count: 0,
            next_stream_id: 1,
            opened_streams: Vec::new(),
            stream_controls: HashMap::new(),
            next_open_errors: VecDeque::new(),
            poll_calls: Vec::new(),
            poll_responses: VecDeque::new(),
            poll_barrier: None,
            changed: Arc::new(Notify::new()),
        }))
    }
}

struct FakeMultiplexedFactory {
    state: Arc<Mutex<FakeServerState>>,
}

impl FakeMultiplexedFactory {
    fn new(state: Arc<Mutex<FakeServerState>>) -> Arc<Self> {
        Arc::new(Self { state })
    }
}

#[async_trait]
impl EventServerFactory for FakeMultiplexedFactory {
    async fn connect(
        &self,
        _spec: &ServerInstanceSpec,
    ) -> Result<Box<dyn MultiplexedEventConnection>, EventTransportError> {
        let (delay, conn_id, changed) = {
            let mut guard = self.state.lock().unwrap();
            guard.connect_count += 1;
            (
                guard.connect_delay,
                guard.connect_count,
                guard.changed.clone(),
            )
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        changed.notify_waiters();
        Ok(Box::new(FakeMultiplexedConnection {
            conn_id,
            state: self.state.clone(),
        }))
    }
}

struct FakeMultiplexedConnection {
    conn_id: usize,
    state: Arc<Mutex<FakeServerState>>,
}

#[async_trait]
impl MultiplexedEventConnection for FakeMultiplexedConnection {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError> {
        let guard = self.state.lock().unwrap();
        Ok(EventServerDiscovery {
            events_capable: guard.events_capable,
            server_name: Some("fake-multiplexed-mcp".to_owned()),
            server_version: Some("1.0.0".to_owned()),
        })
    }

    async fn list_events_page(
        &self,
        _params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError> {
        let guard = self.state.lock().unwrap();
        let value = json!({
            "events": guard.descriptors,
            "nextCursor": null
        });
        Ok(serde_json::from_value(value).unwrap())
    }

    async fn poll_events(
        &self,
        params: PollEventsParams,
    ) -> Result<PollEventsResult, PollTransportError> {
        let (barrier, scripted, changed) = {
            let mut guard = self.state.lock().unwrap();
            guard.poll_calls.push(RecordedPollCall {
                conn_id: self.conn_id,
                name: params.name.clone(),
                arguments: params.arguments.clone(),
                cursor: params.cursor.clone(),
            });
            let barrier = guard.poll_barrier.clone();
            let scripted = guard.poll_responses.pop_front();
            let changed = guard.changed.clone();
            (barrier, scripted, changed)
        };
        changed.notify_waiters();
        if let Some(barrier) = barrier {
            if barrier.target_event == params.name && barrier.armed.swap(false, Ordering::AcqRel) {
                barrier.entered.notify_waiters();
                barrier.release.notified().await;
            }
        }
        if let Some(res) = scripted {
            return res;
        }
        let next_cursor = format!("poll-next-{}", params.cursor.as_deref().unwrap_or("0"));
        let page: PollEventsResult = serde_json::from_value(json!({
            "events": [{
                "eventId": format!("poll-ev-{}-{}", params.name, next_cursor),
                "name": params.name,
                "timestamp": "2026-12-18T17:30:00Z",
                "data": { "args": params.arguments },
                "cursor": next_cursor
            }],
            "cursor": next_cursor,
            "hasMore": false,
            "nextPollMs": 60000
        }))
        .unwrap();
        Ok(page)
    }

    async fn open_stream(
        &self,
        params: StreamEventsParams,
    ) -> Result<Box<dyn EventStreamReader>, EventTransportError> {
        let (tx, rx) = mpsc::unbounded_channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let changed = {
            let mut guard = self.state.lock().unwrap();
            if let Some(err) = guard.next_open_errors.pop_front() {
                return Err(err);
            }
            let stream_id = guard.next_stream_id;
            guard.next_stream_id += 1;
            guard.opened_streams.push(OpenedStreamRecord {
                conn_id: self.conn_id,
                stream_id,
                name: params.name,
                arguments: params.arguments,
                cursor: params.cursor,
            });
            guard.stream_controls.insert(
                stream_id,
                FakeStreamControl {
                    tx: tx.clone(),
                    cancelled: cancelled.clone(),
                },
            );
            guard.changed.clone()
        };
        changed.notify_waiters();
        Ok(Box::new(FakeEventStreamReader {
            rx,
            cancelled,
            changed,
        }))
    }

    async fn close(&self) -> Result<(), EventTransportError> {
        let changed = {
            let mut guard = self.state.lock().unwrap();
            guard.close_count += 1;
            guard.changed.clone()
        };
        changed.notify_waiters();
        Ok(())
    }
}

struct FakeEventStreamReader {
    rx: mpsc::UnboundedReceiver<FakeStreamFrame>,
    cancelled: Arc<AtomicBool>,
    changed: Arc<Notify>,
}

#[async_trait]
impl EventStreamReader for FakeEventStreamReader {
    async fn next(&mut self) -> Result<Option<EventStreamMessage>, StreamReadError> {
        match self.rx.recv().await {
            Some(FakeStreamFrame::Msg(msg)) => Ok(Some(msg)),
            Some(FakeStreamFrame::Err(err)) => Err(err),
            Some(FakeStreamFrame::Eof) | None => Ok(None),
        }
    }

    async fn cancel(self: Box<Self>) -> Result<(), EventTransportError> {
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_waiters();
        Ok(())
    }
}

fn descriptor(name: &str, delivery: &[&str], meta: Option<Value>) -> EventDescriptor {
    serde_json::from_value(json!({
        "name": name,
        "delivery": delivery,
        "_meta": meta,
    }))
    .unwrap()
}

fn make_event(event_id: &str, name: &str, cursor: Option<&str>) -> EventItem {
    serde_json::from_value(json!({
        "eventId": event_id,
        "name": name,
        "timestamp": "2026-12-18T17:00:00Z",
        "data": { "eventId": event_id },
        "cursor": cursor,
    }))
    .unwrap()
}

fn fast_tuning(queue_capacity: usize) -> ServerHostTuning {
    ServerHostTuning {
        stream_queue_capacity: queue_capacity,
        initial_restart_backoff: Duration::from_millis(20),
        max_restart_backoff: Duration::from_millis(80),
        idle_release_delay: Duration::ZERO,
        auth_recheck_interval: Duration::from_millis(40),
        isolation_context: DEFAULT_ISOLATION_CONTEXT.to_owned(),
        delivery_hook: None,
    }
}

fn write_config(home: &Path, connectors: Value) {
    let config_json = json!({
        "model": { "default": "openai/gpt-5.4" },
        "connectors": connectors,
    });
    std::fs::write(
        persisted_config_path(home),
        serde_json::to_string_pretty(&config_json).unwrap(),
    )
    .unwrap();
}

fn write_credentials(home: &Path, profiles: &[(&str, &str)]) {
    let mut store = CredentialStoreFile::default();
    for (id, secret) in profiles {
        store.profiles.insert(
            (*id).to_owned(),
            CredentialProfileFile {
                material: (*secret).to_owned(),
                ..Default::default()
            },
        );
    }
    save_credential_store_at(&credential_store_path(home), &store).unwrap();
}

fn build_host(home: &Path) -> RuntimeHost {
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf())).unwrap();
    config.user_home_dir = None;
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap()
}

async fn insert_persisted_binding(
    host: &RuntimeHost,
    agent_id: &str,
    connector_id: &str,
    event_name: &str,
    delivery_mode: &str,
    arguments: Map<String, Value>,
    initial_checkpoint: Option<&str>,
) -> InboxBinding {
    let canonical = super::super::canonical_json_object(&arguments);
    let binding_id = mcp_subscription_binding_id(agent_id, connector_id, event_name, &canonical);
    let sub_cfg = PersistedMcpSubscriptionConfig {
        connector_id: connector_id.to_owned(),
        event_name: event_name.to_owned(),
        arguments,
        delivery_mode: delivery_mode.to_owned(),
        retire_on_terminal: false,
        expires_at: None,
        filters: None,
        exclusive: None,
    };
    let config_val = serde_json::to_value(&sub_cfg).unwrap();
    let owner = agent_id.to_owned();
    let bid = binding_id.clone();
    let cp = initial_checkpoint.map(str::to_owned);
    host.with_inbox(move |store| {
        let ensured = store.ensure_mcp_subscription_binding(
            &owner,
            &bid,
            McpSubscriptionOptions {
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config: config_val,
            },
            Utc::now(),
        )?;
        if let Some(cp) = cp {
            let scope = holon_inbox::BindingScope {
                owner_agent_id: &owner,
                binding_id: &bid,
                generation: ensured.binding.generation,
            };
            store.activate_and_ingest_batch(
                scope,
                &[],
                holon_inbox::BatchProgress {
                    remote_checkpoint: Some(&cp),
                    gap_detected: None,
                },
                Utc::now(),
            )?;
            Ok(store.get_binding(&owner, &bid)?.unwrap())
        } else {
            Ok(ensured.binding)
        }
    })
    .await
    .unwrap()
}

async fn wait_until<F>(timeout: Duration, mut predicate: F)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for test condition"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_until_async<F, Fut>(timeout: Duration, mut predicate: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for async test condition"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn send_frame(state: &Arc<Mutex<FakeServerState>>, stream_id: usize, frame: FakeStreamFrame) {
    let guard = state.lock().unwrap();
    let ctrl = guard
        .stream_controls
        .get(&stream_id)
        .expect("stream control must exist");
    let _ = ctrl.tx.send(frame);
}

fn stream_ids_for_arg(state: &Arc<Mutex<FakeServerState>>, key: &str, val: Value) -> Vec<usize> {
    let guard = state.lock().unwrap();
    guard
        .opened_streams
        .iter()
        .filter(|rec| rec.arguments.get(key) == Some(&val))
        .map(|rec| rec.stream_id)
        .collect()
}

async fn entry_count(host: &RuntimeHost, agent_id: &str, binding_id: &str) -> usize {
    let owner = agent_id.to_owned();
    let bid = binding_id.to_owned();
    host.with_inbox(move |store| {
        let page = store.read_entries(
            &owner,
            ReadQuery {
                after_position: 0,
                limit: Some(200),
                include_acked: true,
                binding_id: Some(&bid),
                ..Default::default()
            },
            Utc::now(),
        )?;
        Ok(page.entries.len())
    })
    .await
    .unwrap()
}

async fn get_binding(host: &RuntimeHost, agent_id: &str, binding_id: &str) -> InboxBinding {
    let owner = agent_id.to_owned();
    let bid = binding_id.to_owned();
    host.with_inbox(move |store| store.get_binding(&owner, &bid))
        .await
        .unwrap()
        .expect("binding must exist")
}

// ---------------------------------------------------------------------------
// 1. Delivery mode negotiation & capability mapping tests
// ---------------------------------------------------------------------------

#[test]
fn delivery_mode_negotiation_matrix_for_new_bindings() {
    let make_cfg = |allowed_delivery: Vec<&str>| {
        let mut cfg = ConnectorConfigFile::default();
        cfg.instances.insert(
            "demo".to_owned(),
            ConnectorInstanceConfigFile {
                enabled: true,
                description: None,
                transport: ConnectorTransportConfigFile::StreamableHttp {
                    url: "https://example.test/mcp".to_owned(),
                },
                credential_profile: None,
                env: Default::default(),
                min_poll_interval_ms: None,
                connect_timeout_ms: None,
                request_timeout_ms: None,
                close_timeout_ms: None,
                idle_ttl_secs: None,
                session_scope: None,
                poll_scope: None,
                exclusive_keys: Vec::new(),
            },
        );
        cfg.bindings.push(ConnectorBindingConfigFile {
            agent_id: "default".to_owned(),
            connector_id: "demo".to_owned(),
            tools: Vec::new(),
            events: vec![McpEventBindingConfigFile {
                event_name: "demo.events".to_owned(),
                allowed_arguments: Default::default(),
                allowed_delivery: allowed_delivery.into_iter().map(str::to_owned).collect(),
            }],
        });
        cfg
    };

    let empty_args = Map::new();
    let default_grant_cfg = make_cfg(vec![]);
    let poll_only_cfg = make_cfg(vec!["poll"]);
    let stream_only_cfg = make_cfg(vec!["stream"]);
    let push_only_cfg = make_cfg(vec!["push"]);

    let default_grant = default_grant_cfg
        .resolve_event_binding("default", Some("demo"), "demo.events", &empty_args)
        .unwrap();
    let poll_only = poll_only_cfg
        .resolve_event_binding("default", Some("demo"), "demo.events", &empty_args)
        .unwrap();
    let stream_only = stream_only_cfg
        .resolve_event_binding("default", Some("demo"), "demo.events", &empty_args)
        .unwrap();
    let push_only = push_only_cfg
        .resolve_event_binding("default", Some("demo"), "demo.events", &empty_args)
        .unwrap();

    // Consistent capability mapping: push <-> stream equivalent; poll-only never relaxed.
    assert!(default_grant.allows_delivery("poll"));
    assert!(default_grant.allows_delivery("stream"));
    assert!(default_grant.allows_delivery("push"));
    assert!(poll_only.allows_delivery("poll"));
    assert!(!poll_only.allows_delivery("stream"));
    assert!(!poll_only.allows_delivery("push"));
    assert!(!stream_only.allows_delivery("poll"));
    assert!(stream_only.allows_delivery("stream"));
    assert!(stream_only.allows_delivery("push"));
    assert!(!push_only.allows_delivery("poll"));
    assert!(push_only.allows_delivery("stream"));
    assert!(push_only.allows_delivery("push"));

    let adv = |modes: &[&str]| -> Vec<String> { modes.iter().map(|s| (*s).to_owned()).collect() };

    // Dual mode ["push", "poll"]:
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["push", "poll"]),
            &default_grant,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "push"
    );
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["push", "poll"]),
            &default_grant,
            McpDeliveryPreference::Poll
        )
        .unwrap(),
        "poll"
    );
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["push", "poll"]),
            &default_grant,
            McpDeliveryPreference::Stream
        )
        .unwrap(),
        "push"
    );
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["push", "poll"]),
            &poll_only,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "poll"
    );
    assert!(super::super::select_delivery_mode(
        &adv(&["push", "poll"]),
        &poll_only,
        McpDeliveryPreference::Stream
    )
    .is_err());
    assert!(super::super::select_delivery_mode(
        &adv(&["push", "poll"]),
        &push_only,
        McpDeliveryPreference::Poll
    )
    .is_err());

    // Push-only ["push"]:
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["push"]),
            &default_grant,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "push"
    );
    assert!(super::super::select_delivery_mode(
        &adv(&["push"]),
        &poll_only,
        McpDeliveryPreference::Auto
    )
    .is_err());
    assert!(super::super::select_delivery_mode(
        &adv(&["push"]),
        &default_grant,
        McpDeliveryPreference::Poll
    )
    .is_err());

    // Poll-only ["poll"] and undeclared []:
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["poll"]),
            &default_grant,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "poll"
    );
    assert_eq!(
        super::super::select_delivery_mode(&adv(&[]), &default_grant, McpDeliveryPreference::Auto)
            .unwrap(),
        "poll"
    );
    assert!(super::super::select_delivery_mode(
        &adv(&[]),
        &stream_only,
        McpDeliveryPreference::Auto
    )
    .is_err());
    assert!(super::super::select_delivery_mode(
        &adv(&["poll"]),
        &default_grant,
        McpDeliveryPreference::Stream
    )
    .is_err());

    // Legacy stream compatibility and push > stream > poll priority:
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["stream", "poll"]),
            &push_only,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "stream"
    );
    assert_eq!(
        super::super::select_delivery_mode(
            &adv(&["stream", "push", "poll"]),
            &default_grant,
            McpDeliveryPreference::Auto
        )
        .unwrap(),
        "push"
    );

    // Persisted mode compatibility mapping:
    assert!(descriptor_supports_persisted_mode(
        &adv(&["push"]),
        "stream"
    ));
    assert!(descriptor_supports_persisted_mode(
        &adv(&["push", "poll"]),
        "stream"
    ));
    assert!(descriptor_supports_persisted_mode(
        &adv(&["stream"]),
        "push"
    ));
    assert!(!descriptor_supports_persisted_mode(
        &adv(&["poll"]),
        "stream"
    ));
    assert!(!descriptor_supports_persisted_mode(&adv(&["poll"]), "push"));
    assert!(!descriptor_supports_persisted_mode(&adv(&[]), "push"));
    assert!(descriptor_supports_persisted_mode(
        &adv(&["push", "poll"]),
        "poll"
    ));
    assert!(descriptor_supports_persisted_mode(&adv(&[]), "poll"));
    assert!(!descriptor_supports_persisted_mode(&adv(&["push"]), "poll"));
    assert!(!descriptor_supports_persisted_mode(
        &adv(&["stream"]),
        "poll"
    ));

    // JSON alias for McpDeliveryPreference:
    let pref: McpDeliveryPreference = serde_json::from_value(json!("push")).unwrap();
    assert_eq!(pref, McpDeliveryPreference::Stream);

    // Config upsert accepts push alongside poll/stream:
    let mut editable = default_grant_cfg.clone();
    editable
        .upsert_binding(
            "default",
            "demo",
            &[],
            &[McpEventBindingConfigFile {
                event_name: "demo.push_only".to_owned(),
                allowed_arguments: Default::default(),
                allowed_delivery: vec!["push".to_owned()],
            }],
        )
        .unwrap();
    assert_eq!(
        McpDeliveryCapability::from_mode("push"),
        Some(McpDeliveryCapability::Stream)
    );

    // Diagnosis recognizes persisted push delivery mode as valid config:
    let diag = diagnosis::summarize(
        holon_inbox::McpSubscriptionDiagnosticRow {
            binding_id: "mcp:push".to_owned(),
            generation: 1,
            status: BindingStatus::Active,
            stop_reason: None,
            has_checkpoint: true,
            gap_detected: false,
            failure_kind: None,
            config_json: Some(
                json!({
                    "connector_id": "demo",
                    "event_name": "demo.events",
                    "delivery_mode": "push"
                })
                .to_string(),
            ),
        },
        Some(&default_grant_cfg),
        None,
    );
    assert_eq!(
        diag.diagnosis.reason_code,
        crate::mcp::McpSubscriptionReasonCode::Healthy
    );
}

// ---------------------------------------------------------------------------
// 2. Same-boundary 10 bindings = 1 process, 1 connection, 10 streams,
//    independent cancel, slow reader + overflow isolation, release on last cancel
// ---------------------------------------------------------------------------

struct SlowBindingHook {
    target_binding_id: String,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    armed: AtomicBool,
}

#[async_trait]
impl StreamDeliveryHook for SlowBindingHook {
    async fn before_commit(&self, binding_id: &str, _item: &EventItem) -> StreamHookDecision {
        if binding_id == self.target_binding_id && self.armed.swap(false, Ordering::AcqRel) {
            self.entered.notify_waiters();
            self.release.notified().await;
        }
        StreamHookDecision::Proceed
    }
}

#[tokio::test]
async fn same_boundary_ten_bindings_share_one_connection_isolate_slow_and_cancel_and_release_last()
{
    let home = tempdir().unwrap();
    write_credentials(home.path(), &[("cred-a", "super-secret-token-alpha")]);
    write_config(
        home.path(),
        json!({
            "instances": {
                "gh": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "fake-gh-mcp",
                    "credential_profile": "cred-a",
                    "env": { "TOKEN": "{{secret}}" }
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "gh",
                "events": [
                    { "event_name": "github.pr.activity", "allowed_delivery": ["push", "poll"] },
                    { "event_name": "github.pr.checks_settled", "allowed_delivery": ["push"] }
                ],
                "tools": []
            }]
        }),
    );

    let host = build_host(home.path());
    let fake_state = FakeServerState::new(vec![
        descriptor("github.pr.activity", &["push", "poll"], None),
        descriptor("github.pr.checks_settled", &["push"], None),
    ]);
    // Add small connect delay to prove 10 concurrent initial startups coalesce into 1 connect.
    fake_state.lock().unwrap().connect_delay = Duration::from_millis(30);

    // Prepare 10 bindings spanning 2 event names and 10 distinct arguments.
    let mut bindings = Vec::new();
    for i in 0..10u64 {
        let event_name = if i % 2 == 0 {
            "github.pr.activity"
        } else {
            "github.pr.checks_settled"
        };
        let mut args = Map::new();
        args.insert("number".to_owned(), json!(i));
        let binding =
            insert_persisted_binding(&host, "default", "gh", event_name, "push", args, None).await;
        bindings.push(binding);
    }

    let slow_entered = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());
    let hook = Arc::new(SlowBindingHook {
        target_binding_id: bindings[1].spec.binding_id.clone(),
        entered: slow_entered.clone(),
        release: slow_release.clone(),
        armed: AtomicBool::new(true),
    });

    let mut tuning = fast_tuning(2); // tiny bounded queue to trigger deterministic overflow on slow binding #1
    tuning.delivery_hook = Some(hook);
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

    // Launch all 10 bindings concurrently.
    let mut cancels = Vec::new();
    let mut handles = Vec::new();
    for binding in &bindings {
        let cancel = CancellationToken::new();
        let sub_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(binding.spec.config.clone()).unwrap();
        let handle = tokio::spawn(run_hosted_stream_worker(
            host.clone(),
            binding.spec.owner_agent_id.clone(),
            binding.spec.binding_id.clone(),
            binding.generation,
            sub_cfg,
            cancel.clone(),
        ));
        cancels.push(cancel);
        handles.push(handle);
    }

    // Wait for all 10 streams to open on the SINGLE shared connection.
    wait_until(Duration::from_secs(5), || {
        fake_state.lock().unwrap().opened_streams.len() == 10
    })
    .await;

    {
        let guard = fake_state.lock().unwrap();
        assert_eq!(
            guard.connect_count, 1,
            "10 concurrent bindings must start 1 process/connection"
        );
        assert_eq!(guard.close_count, 0);
        assert!(guard.opened_streams.iter().all(|rec| rec.conn_id == 1));
    }
    let snap = host.inner.mcp_host.server_host.snapshot();
    assert_eq!(snap.active_instances.len(), 1);
    assert_eq!(snap.active_instances[0].ref_count, 10);
    assert!(!snap.active_instances[0].short_id.contains("super-secret"));

    // Confirm Active + deliver 1 initial event on each of the 10 streams.
    for i in 0..10u64 {
        let sid = stream_ids_for_arg(&fake_state, "number", json!(i))[0];
        let event_name = if i % 2 == 0 {
            "github.pr.activity"
        } else {
            "github.pr.checks_settled"
        };
        send_frame(
            &fake_state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Active {
                cursor: Some(format!("init-{i}")),
                truncated: false,
                heartbeat_ms: Some(1000),
            }),
        );
        if i != 1 {
            send_frame(
                &fake_state,
                sid,
                FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                    &format!("ev-{i}-1"),
                    event_name,
                    Some(&format!("cur-{i}-1")),
                ))),
            );
        }
    }

    // Wait for binding #1 Active commit so its baseline cursor is `init-1`, and peers committed `ev-i-1`.
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let b0 = bindings[0].spec.binding_id.clone();
        let b1 = bindings[1].spec.binding_id.clone();
        let b9 = bindings[9].spec.binding_id.clone();
        async move {
            entry_count(&host, "default", &b0).await == 1
                && entry_count(&host, "default", &b9).await == 1
                && get_binding(&host, "default", &b1)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    == Some("init-1")
        }
    })
    .await;

    // 1) Cancel binding #0: ONLY stream #0 cancels; peers #2..#9 stay alive and healthy.
    let stream0_id = stream_ids_for_arg(&fake_state, "number", json!(0))[0];
    cancels[0].cancel();
    handles.remove(0).await.unwrap();
    wait_until(Duration::from_secs(3), || {
        fake_state
            .lock()
            .unwrap()
            .stream_controls
            .get(&stream0_id)
            .unwrap()
            .cancelled
            .load(Ordering::Acquire)
    })
    .await;
    assert_eq!(fake_state.lock().unwrap().close_count, 0);
    assert_eq!(
        host.inner.mcp_host.server_host.snapshot().active_instances[0].ref_count,
        9
    );

    // 2) Slow reader + bounded queue overflow on binding #1:
    // Send 1 event to stall binding #1 inside its hook, then flood > queue_capacity (2) events.
    let stream1_id = stream_ids_for_arg(&fake_state, "number", json!(1))[0];
    send_frame(
        &fake_state,
        stream1_id,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "ev-1-slow",
            "github.pr.checks_settled",
            Some("cur-1-slow"),
        ))),
    );
    slow_entered.notified().await;

    // Flood 5 events into stream #1 while binding #1 is stalled -> triggers bounded queue overflow.
    for seq in 0..5 {
        send_frame(
            &fake_state,
            stream1_id,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                &format!("ev-1-flood-{seq}"),
                "github.pr.checks_settled",
                Some(&format!("cur-1-flood-{seq}")),
            ))),
        );
    }

    // While binding #1 is stalled & overflowed, peer binding #9 still receives and commits immediately!
    let stream9_id = stream_ids_for_arg(&fake_state, "number", json!(9))[0];
    send_frame(
        &fake_state,
        stream9_id,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "ev-9-2",
            "github.pr.checks_settled",
            Some("cur-9-2"),
        ))),
    );
    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let b9 = bindings[9].spec.binding_id.clone();
        async move { entry_count(&host, "default", &b9).await == 2 }
    })
    .await;

    // Release slow binding #1 -> it observes overflow, cancels stream1_id, does NOT commit
    // partially skipped events, keeps connection #1 alive, and re-opens stream #1 from `init-1`!
    slow_release.notify_waiters();
    wait_until(Duration::from_secs(5), || {
        stream_ids_for_arg(&fake_state, "number", json!(1)).len() >= 2
    })
    .await;
    {
        let guard = fake_state.lock().unwrap();
        assert_eq!(
            guard.connect_count, 1,
            "single-stream overflow must NOT tear down shared connection"
        );
        let s1_records: Vec<_> = guard
            .opened_streams
            .iter()
            .filter(|rec| rec.arguments.get("number") == Some(&json!(1)))
            .collect();
        assert_eq!(s1_records.len(), 2);
        assert_eq!(s1_records[1].conn_id, 1);
        assert_eq!(
            s1_records[1].cursor.as_deref(),
            Some("init-1"),
            "overflow recovery must resume from last committed cursor without skipping"
        );
    }
    // Deliver recovered event on the reopened stream #1.
    let reopened_s1 = stream_ids_for_arg(&fake_state, "number", json!(1))[1];
    send_frame(
        &fake_state,
        reopened_s1,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("init-1".to_owned()),
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    send_frame(
        &fake_state,
        reopened_s1,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "ev-1-recovered",
            "github.pr.checks_settled",
            Some("cur-1-recovered"),
        ))),
    );
    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let b1 = bindings[1].spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &b1)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("cur-1-recovered")
        }
    })
    .await;

    // 3) Cancel remaining 9 bindings -> last cancel releases & closes the shared connection!
    for i in 1..10 {
        cancels[i].cancel();
    }
    for handle in handles {
        handle.await.unwrap();
    }
    assert_eq!(
        fake_state.lock().unwrap().close_count,
        1,
        "releasing last binding must close shared process/connection"
    );
    assert!(host
        .inner
        .mcp_host
        .server_host
        .snapshot()
        .active_instances
        .is_empty());
    // Tool session pool must remain untouched (event-only reuse).
    assert!(host.mcp_list_sessions().await.is_empty());
}

// ---------------------------------------------------------------------------
// 3. Security boundary isolation: cross-credential, grant, version, env never reuse
// ---------------------------------------------------------------------------

#[test]
fn cross_credential_grant_version_and_isolation_boundaries_never_reuse_instance() {
    let home_a = tempdir().unwrap();
    let home_b = tempdir().unwrap();

    // Create two distinct executable files on disk to verify resolved binary version digest.
    let bin_v1 = home_a.path().join("fake-bin-v1");
    let bin_v2 = home_a.path().join("fake-bin-v2");
    std::fs::write(&bin_v1, b"#!/bin/sh\necho v1\n").unwrap();
    std::fs::write(&bin_v2, b"#!/bin/sh\necho v2-different-length\n").unwrap();

    let make_inst = |program: &Path,
                     cred_profile: Option<&str>,
                     session_scope: Option<holon_config::McpSessionScope>| {
        ConnectorInstanceConfigFile {
            enabled: true,
            description: Some("desc".to_owned()),
            transport: ConnectorTransportConfigFile::Stdio {
                program: program.to_string_lossy().into_owned(),
                args: vec!["--serve".to_owned()],
            },
            credential_profile: cred_profile.map(str::to_owned),
            env: [("TOKEN".to_owned(), "{{secret}}".to_owned())]
                .into_iter()
                .collect(),
            min_poll_interval_ms: Some(1000),
            connect_timeout_ms: Some(5000),
            request_timeout_ms: Some(5000),
            close_timeout_ms: Some(2000),
            idle_ttl_secs: Some(60),
            session_scope,
            poll_scope: None,
            exclusive_keys: vec!["tool-key-1".to_owned()],
        }
    };

    let mut cfg = ConnectorConfigFile::default();
    cfg.instances.insert(
        "conn-a".to_owned(),
        make_inst(
            &bin_v1,
            Some("cred-1"),
            Some(holon_config::McpSessionScope::PerAgent),
        ),
    );
    cfg.instances.insert(
        "conn-b".to_owned(),
        make_inst(
            &bin_v1,
            Some("cred-1"),
            Some(holon_config::McpSessionScope::PerAgent),
        ),
    );
    cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-a".to_owned(),
        connector_id: "conn-a".to_owned(),
        tools: vec!["tool_a".to_owned()],
        events: vec![
            McpEventBindingConfigFile {
                event_name: "ev.one".to_owned(),
                allowed_arguments: Default::default(),
                allowed_delivery: vec!["push".to_owned()],
            },
            McpEventBindingConfigFile {
                event_name: "ev.two".to_owned(),
                allowed_arguments: Default::default(),
                allowed_delivery: vec!["push".to_owned()],
            },
        ],
    });
    cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-b".to_owned(),
        connector_id: "conn-a".to_owned(),
        tools: vec![],
        events: vec![McpEventBindingConfigFile {
            event_name: "ev.one".to_owned(),
            allowed_arguments: Default::default(),
            allowed_delivery: vec!["push".to_owned()],
        }],
    });
    cfg.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent-a".to_owned(),
        connector_id: "conn-b".to_owned(),
        tools: vec![],
        events: vec![McpEventBindingConfigFile {
            event_name: "ev.one".to_owned(),
            allowed_arguments: Default::default(),
            allowed_delivery: vec!["push".to_owned()],
        }],
    });

    let rev1 = credential_profile_fingerprint(&CredentialProfileFile {
        material: "plaintext-secret-v1".to_owned(),
        ..Default::default()
    });
    let rev2 = credential_profile_fingerprint(&CredentialProfileFile {
        material: "plaintext-secret-v2".to_owned(),
        ..Default::default()
    });

    let inst_base = cfg.instances.get("conn-a").unwrap();
    let k_base = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        inst_base,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();

    // Never leaks plaintext secrets in Display or Debug.
    assert!(!k_base.short_id().contains("plaintext-secret"));
    assert!(!format!("{k_base:?}").contains("plaintext-secret"));

    // Tool-only fields do NOT split event instances.
    let mut inst_diff_tool_opts = inst_base.clone();
    inst_diff_tool_opts.idle_ttl_secs = Some(999);
    inst_diff_tool_opts.session_scope = Some(holon_config::McpSessionScope::Shared);
    inst_diff_tool_opts.exclusive_keys = vec!["other-tool-key".to_owned()];
    let k_same = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        &inst_diff_tool_opts,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_eq!(k_base, k_same);

    // 1) Different connector installation -> distinct key.
    let k_other_conn = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-b",
        cfg.instances.get("conn-b").unwrap(),
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_other_conn);

    // 2) Different credential profile -> distinct key.
    let inst_other_cred = make_inst(&bin_v1, Some("cred-2"), None);
    let k_other_cred = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        &inst_other_cred,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_other_cred);

    // 3) Same credential profile, rotated secret revision -> distinct key.
    let k_rotated_cred = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        inst_base,
        Some(&rev2),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_rotated_cred);

    // 4) Different effective authorization (agent-b has subset of events) -> distinct key.
    let k_other_grant = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-b",
        "conn-a",
        inst_base,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_other_grant);

    // 5) Different resolved binary version -> distinct key.
    let inst_v2 = make_inst(&bin_v2, Some("cred-1"), None);
    let k_other_version = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        &inst_v2,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_other_version);

    // 6) Different isolation environment or home_dir -> distinct key.
    let k_other_iso = keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        inst_base,
        Some(&rev1),
        "sandbox-isolated-2",
    )
    .unwrap();
    assert_ne!(k_base, k_other_iso);

    let k_other_home = keys::compute_server_instance_key(
        home_b.path(),
        &cfg,
        "agent-a",
        "conn-a",
        inst_base,
        Some(&rev1),
        DEFAULT_ISOLATION_CONTEXT,
    )
    .unwrap();
    assert_ne!(k_base, k_other_home);

    // 7) Missing credential revision when profile is configured fails closed.
    assert!(keys::compute_server_instance_key(
        home_a.path(),
        &cfg,
        "agent-a",
        "conn-a",
        inst_base,
        None,
        DEFAULT_ISOLATION_CONTEXT,
    )
    .is_err());
}

// ---------------------------------------------------------------------------
// 4. Revocation & credential rotation reject late messages from old stream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn revocation_and_credential_rotation_reject_late_messages_from_old_stream() {
    // Part A: Grant revocation immediately fences late messages before inbox commit.
    {
        let home = tempdir().unwrap();
        write_credentials(home.path(), &[("cred-a", "secret-v1")]);
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-gh-mcp",
                        "credential_profile": "cred-a",
                        "env": { "TOKEN": "{{secret}}" }
                    }
                },
                "bindings": [{
                    "agent_id": "default",
                    "connector_id": "gh",
                    "events": [
                        { "event_name": "github.pr.activity", "allowed_delivery": ["push"] }
                    ],
                    "tools": []
                }]
            }),
        );
        let host = build_host(home.path());
        let fake_state =
            FakeServerState::new(vec![descriptor("github.pr.activity", &["push"], None)]);
        // Long auth recheck interval so the late event hits commit_mcp_items BEFORE any periodic tick!
        let mut tuning = fast_tuning(16);
        tuning.auth_recheck_interval = Duration::from_secs(60);
        host.inner
            .mcp_host
            .server_host
            .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

        let binding = insert_persisted_binding(
            &host,
            "default",
            "gh",
            "github.pr.activity",
            "push",
            Map::new(),
            None,
        )
        .await;
        let sub_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(binding.spec.config.clone()).unwrap();
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(run_hosted_stream_worker(
            host.clone(),
            "default".to_owned(),
            binding.spec.binding_id.clone(),
            binding.generation,
            sub_cfg,
            cancel.clone(),
        ));

        wait_until(Duration::from_secs(3), || {
            fake_state.lock().unwrap().opened_streams.len() == 1
        })
        .await;
        let sid = fake_state.lock().unwrap().opened_streams[0].stream_id;
        send_frame(
            &fake_state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Active {
                cursor: Some("c0".to_owned()),
                truncated: false,
                heartbeat_ms: Some(1000),
            }),
        );
        send_frame(
            &fake_state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                "ev-before-revoke",
                "github.pr.activity",
                Some("c1"),
            ))),
        );
        wait_until_async(Duration::from_secs(3), || {
            let host = host.clone();
            let bid = binding.spec.binding_id.clone();
            async move { entry_count(&host, "default", &bid).await == 1 }
        })
        .await;

        // Revoke push grant (narrow to poll-only) in config.json.
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-gh-mcp",
                        "credential_profile": "cred-a",
                        "env": { "TOKEN": "{{secret}}" }
                    }
                },
                "bindings": [{
                    "agent_id": "default",
                    "connector_id": "gh",
                    "events": [
                        { "event_name": "github.pr.activity", "allowed_delivery": ["poll"] }
                    ],
                    "tools": []
                }]
            }),
        );

        // Emit late event from the still-open old stream -> MUST be fenced and never committed!
        send_frame(
            &fake_state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                "ev-after-revoke",
                "github.pr.activity",
                Some("c2"),
            ))),
        );
        worker.await.unwrap();

        let after = get_binding(&host, "default", &binding.spec.binding_id).await;
        assert_eq!(after.spec.status, BindingStatus::Paused);
        assert_eq!(
            after.stop_reason,
            Some(BindingStopReason::AuthorizationRevoked)
        );
        assert_eq!(after.remote_checkpoint.as_deref(), Some("c1"));
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            1
        );
    }

    // Part B: Credential rotation rejects late message from old stream and rebinds cleanly to a new instance.
    {
        let home = tempdir().unwrap();
        write_credentials(home.path(), &[("cred-a", "secret-v1")]);
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-gh-mcp",
                        "credential_profile": "cred-a",
                        "env": { "TOKEN": "{{secret}}" }
                    }
                },
                "bindings": [{
                    "agent_id": "default",
                    "connector_id": "gh",
                    "events": [
                        { "event_name": "github.pr.activity", "allowed_delivery": ["push"] }
                    ],
                    "tools": []
                }]
            }),
        );
        let host = build_host(home.path());
        let fake_state =
            FakeServerState::new(vec![descriptor("github.pr.activity", &["push"], None)]);
        let mut tuning = fast_tuning(16);
        tuning.auth_recheck_interval = Duration::from_secs(60);
        host.inner
            .mcp_host
            .server_host
            .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

        let binding = insert_persisted_binding(
            &host,
            "default",
            "gh",
            "github.pr.activity",
            "push",
            Map::new(),
            None,
        )
        .await;
        let sub_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(binding.spec.config.clone()).unwrap();
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(run_hosted_stream_worker(
            host.clone(),
            "default".to_owned(),
            binding.spec.binding_id.clone(),
            binding.generation,
            sub_cfg,
            cancel.clone(),
        ));

        wait_until(Duration::from_secs(3), || {
            fake_state.lock().unwrap().opened_streams.len() == 1
        })
        .await;
        let old_sid = fake_state.lock().unwrap().opened_streams[0].stream_id;
        send_frame(
            &fake_state,
            old_sid,
            FakeStreamFrame::Msg(EventStreamMessage::Active {
                cursor: Some("rot-c0".to_owned()),
                truncated: false,
                heartbeat_ms: Some(1000),
            }),
        );
        send_frame(
            &fake_state,
            old_sid,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                "ev-rot-1",
                "github.pr.activity",
                Some("rot-c1"),
            ))),
        );
        wait_until_async(Duration::from_secs(3), || {
            let host = host.clone();
            let bid = binding.spec.binding_id.clone();
            async move { entry_count(&host, "default", &bid).await == 1 }
        })
        .await;

        // Rotate credential secret from secret-v1 -> secret-v2.
        write_credentials(home.path(), &[("cred-a", "secret-v2")]);

        // Emit late event on old stream -> MUST be rejected by StreamFence (CredentialStoreLock),
        // close old instance, and open a NEW instance generation resuming from `rot-c1`!
        send_frame(
            &fake_state,
            old_sid,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                "ev-stale-from-old-cred",
                "github.pr.activity",
                Some("rot-c2-stale"),
            ))),
        );

        wait_until(Duration::from_secs(5), || {
            let guard = fake_state.lock().unwrap();
            guard.connect_count == 2 && guard.close_count == 1 && guard.opened_streams.len() == 2
        })
        .await;

        // Verify the stale event did NOT enter inbox.db and the new stream resumed at `rot-c1`.
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            1
        );
        let new_rec = fake_state.lock().unwrap().opened_streams[1].clone();
        assert_eq!(new_rec.conn_id, 2);
        assert_eq!(new_rec.cursor.as_deref(), Some("rot-c1"));

        // Deliver fresh event on the new credential's stream -> commits cleanly!
        send_frame(
            &fake_state,
            new_rec.stream_id,
            FakeStreamFrame::Msg(EventStreamMessage::Active {
                cursor: Some("rot-c1".to_owned()),
                truncated: false,
                heartbeat_ms: Some(1000),
            }),
        );
        send_frame(
            &fake_state,
            new_rec.stream_id,
            FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                "ev-rot-2",
                "github.pr.activity",
                Some("rot-c2"),
            ))),
        );
        wait_until_async(Duration::from_secs(3), || {
            let host = host.clone();
            let bid = binding.spec.binding_id.clone();
            async move {
                get_binding(&host, "default", &bid)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    == Some("rot-c2")
            }
        })
        .await;
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            2
        );

        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(fake_state.lock().unwrap().close_count, 2);
    }
}

// ---------------------------------------------------------------------------
// 5. Fault injection: unified crash backoff, per-binding grant recheck,
//    divergent cursors, pre-commit crash (no skip), duplicate delivery, truncated gap
// ---------------------------------------------------------------------------

struct CrashOnceBeforeCommitHook {
    target_binding_id: String,
    target_event_id: String,
    fired: AtomicBool,
    on_crash: Arc<Notify>,
}

#[async_trait]
impl StreamDeliveryHook for CrashOnceBeforeCommitHook {
    async fn before_commit(&self, binding_id: &str, item: &EventItem) -> StreamHookDecision {
        if binding_id == self.target_binding_id
            && item.event_id == self.target_event_id
            && !self.fired.swap(true, Ordering::AcqRel)
        {
            self.on_crash.notify_waiters();
            return StreamHookDecision::CrashConnectionBeforeCommit;
        }
        StreamHookDecision::Proceed
    }
}

#[tokio::test]
async fn crash_unified_backoff_rechecks_grants_and_recovers_independent_cursors_without_skipping() {
    let home = tempdir().unwrap();
    write_credentials(home.path(), &[("cred-a", "secret-v1")]);
    write_config(
        home.path(),
        json!({
            "instances": {
                "gh": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "fake-gh-mcp",
                    "credential_profile": "cred-a",
                    "env": { "TOKEN": "{{secret}}" }
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "gh",
                "events": [
                    { "event_name": "github.pr.activity", "allowed_delivery": ["push"] },
                    { "event_name": "github.pr.checks_settled", "allowed_delivery": ["push"] }
                ],
                "tools": []
            }]
        }),
    );

    let host = build_host(home.path());
    let fake_state = FakeServerState::new(vec![
        descriptor("github.pr.activity", &["push"], None),
        descriptor("github.pr.checks_settled", &["push"], None),
    ]);

    let mut args_a = Map::new();
    args_a.insert("pr".to_owned(), json!("A"));
    let mut args_b = Map::new();
    args_b.insert("pr".to_owned(), json!("B"));
    let mut args_c = Map::new();
    args_c.insert("pr".to_owned(), json!("C"));

    let b_a = insert_persisted_binding(
        &host,
        "default",
        "gh",
        "github.pr.activity",
        "push",
        args_a,
        None,
    )
    .await;
    let b_b = insert_persisted_binding(
        &host,
        "default",
        "gh",
        "github.pr.activity",
        "push",
        args_b,
        None,
    )
    .await;
    let b_c = insert_persisted_binding(
        &host,
        "default",
        "gh",
        "github.pr.checks_settled",
        "push",
        args_c,
        None,
    )
    .await;

    let crashed_notify = Arc::new(Notify::new());
    let mut tuning = fast_tuning(16);
    tuning.initial_restart_backoff = Duration::from_millis(80);
    tuning.delivery_hook = Some(Arc::new(CrashOnceBeforeCommitHook {
        target_binding_id: b_b.spec.binding_id.clone(),
        target_event_id: "b-2".to_owned(),
        fired: AtomicBool::new(false),
        on_crash: crashed_notify.clone(),
    }));
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

    let cancel_a = CancellationToken::new();
    let cancel_b = CancellationToken::new();
    let cancel_c = CancellationToken::new();

    let spawn_one = |b: &InboxBinding, c: &CancellationToken| {
        let sub_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(b.spec.config.clone()).unwrap();
        tokio::spawn(run_hosted_stream_worker(
            host.clone(),
            "default".to_owned(),
            b.spec.binding_id.clone(),
            b.generation,
            sub_cfg,
            c.clone(),
        ))
    };
    let h_a = spawn_one(&b_a, &cancel_a);
    let h_b = spawn_one(&b_b, &cancel_b);
    let h_c = spawn_one(&b_c, &cancel_c);

    wait_until(Duration::from_secs(3), || {
        fake_state.lock().unwrap().opened_streams.len() == 3
    })
    .await;
    assert_eq!(fake_state.lock().unwrap().connect_count, 1);

    let sid_a = stream_ids_for_arg(&fake_state, "pr", json!("A"))[0];
    let sid_b = stream_ids_for_arg(&fake_state, "pr", json!("B"))[0];
    let sid_c = stream_ids_for_arg(&fake_state, "pr", json!("C"))[0];

    // Advance A to cur-a2, B to cur-b1, C to cur-c1 (different progress per binding).
    send_frame(
        &fake_state,
        sid_a,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-a0".to_owned()),
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    send_frame(
        &fake_state,
        sid_a,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "a-1",
            "github.pr.activity",
            Some("cur-a1"),
        ))),
    );
    send_frame(
        &fake_state,
        sid_a,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "a-2",
            "github.pr.activity",
            Some("cur-a2"),
        ))),
    );
    send_frame(
        &fake_state,
        sid_b,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-b0".to_owned()),
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    send_frame(
        &fake_state,
        sid_b,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "b-1",
            "github.pr.activity",
            Some("cur-b1"),
        ))),
    );
    send_frame(
        &fake_state,
        sid_c,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-c0".to_owned()),
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    send_frame(
        &fake_state,
        sid_c,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "c-1",
            "github.pr.checks_settled",
            Some("cur-c1"),
        ))),
    );

    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let ida = b_a.spec.binding_id.clone();
        let idb = b_b.spec.binding_id.clone();
        let idc = b_c.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &ida)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("cur-a2")
                && get_binding(&host, "default", &idb)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    == Some("cur-b1")
                && get_binding(&host, "default", &idc)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    == Some("cur-c1")
        }
    })
    .await;

    // Trigger pre-commit crash on B's `b-2` event (cursor `cur-b2` must NOT commit!).
    send_frame(
        &fake_state,
        sid_b,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "b-2",
            "github.pr.activity",
            Some("cur-b2"),
        ))),
    );
    crashed_notify.notified().await;

    // During the unified backoff window, revoke C's event grant (`github.pr.checks_settled`).
    // Notice this also narrows default's effective event grant set -> A & B will cleanly rebind
    // to a new instance key with the narrowed grant, while C retires with AuthorizationRevoked!
    write_config(
        home.path(),
        json!({
            "instances": {
                "gh": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "fake-gh-mcp",
                    "credential_profile": "cred-a",
                    "env": { "TOKEN": "{{secret}}" }
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "gh",
                "events": [
                    { "event_name": "github.pr.activity", "allowed_delivery": ["push"] }
                ],
                "tools": []
            }]
        }),
    );

    // Binding C must retire on per-binding grant recheck and never reopen a stream.
    h_c.await.unwrap();
    let after_c = get_binding(&host, "default", &b_c.spec.binding_id).await;
    assert_eq!(after_c.spec.status, BindingStatus::Paused);
    assert_eq!(
        after_c.stop_reason,
        Some(BindingStopReason::AuthorizationRevoked)
    );
    assert_eq!(stream_ids_for_arg(&fake_state, "pr", json!("C")).len(), 1);

    // Wait for A and B to reopen their streams with their OWN independent committed cursors!
    wait_until(Duration::from_secs(5), || {
        stream_ids_for_arg(&fake_state, "pr", json!("A")).len() == 2
            && stream_ids_for_arg(&fake_state, "pr", json!("B")).len() == 2
    })
    .await;

    let (rec_a2, rec_b2) = {
        let guard = fake_state.lock().unwrap();
        let a2 = guard
            .opened_streams
            .iter()
            .filter(|r| r.arguments.get("pr") == Some(&json!("A")))
            .nth(1)
            .unwrap()
            .clone();
        let b2 = guard
            .opened_streams
            .iter()
            .filter(|r| r.arguments.get("pr") == Some(&json!("B")))
            .nth(1)
            .unwrap()
            .clone();
        (a2, b2)
    };
    assert_eq!(
        rec_a2.conn_id, rec_b2.conn_id,
        "surviving bindings A and B must recover on one shared reconnected instance"
    );
    assert_eq!(rec_a2.cursor.as_deref(), Some("cur-a2"));
    assert_eq!(
        rec_b2.cursor.as_deref(),
        Some("cur-b1"),
        "pre-commit crash must preserve cur-b1 and never skip uncommitted b-2"
    );

    // Deliver out-of-window `truncated: true` to A -> gap_detected must become true!
    send_frame(
        &fake_state,
        rec_a2.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-a9".to_owned()),
            truncated: true,
            heartbeat_ms: Some(1000),
        }),
    );

    // Deliver DUPLICATE `b-1` AND previously-uncommitted `b-2` to B!
    send_frame(
        &fake_state,
        rec_b2.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-b1".to_owned()),
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    send_frame(
        &fake_state,
        rec_b2.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "b-1",
            "github.pr.activity",
            Some("cur-b1"),
        ))),
    );
    send_frame(
        &fake_state,
        rec_b2.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "b-2",
            "github.pr.activity",
            Some("cur-b2"),
        ))),
    );

    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let ida = b_a.spec.binding_id.clone();
        let idb = b_b.spec.binding_id.clone();
        async move {
            let ba = get_binding(&host, "default", &ida).await;
            let bb = get_binding(&host, "default", &idb).await;
            ba.gap_detected
                && ba.remote_checkpoint.as_deref() == Some("cur-a9")
                && bb.remote_checkpoint.as_deref() == Some("cur-b2")
        }
    })
    .await;

    // Duplicate `b-1` was deduplicated; `b-2` was committed once -> exactly 2 entries for B!
    assert_eq!(entry_count(&host, "default", &b_b.spec.binding_id).await, 2);
    assert!(
        !get_binding(&host, "default", &b_b.spec.binding_id)
            .await
            .gap_detected
    );

    cancel_a.cancel();
    cancel_b.cancel();
    h_a.await.unwrap();
    h_b.await.unwrap();
}

// ---------------------------------------------------------------------------
// 6. Non-replayable disconnect gap & CursorExpired gap (preserve cursor!)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn non_replayable_disconnect_and_cursor_expired_report_gap_without_resetting_cursor() {
    let home = tempdir().unwrap();
    write_config(
        home.path(),
        json!({
            "instances": {
                "live": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "fake-live-mcp"
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "live",
                "events": [
                    { "event_name": "live.ephemeral", "allowed_delivery": ["push"] },
                    { "event_name": "live.replayable", "allowed_delivery": ["push"] }
                ],
                "tools": []
            }]
        }),
    );

    let host = build_host(home.path());
    let fake_state = FakeServerState::new(vec![
        descriptor("live.ephemeral", &["push"], None),
        descriptor("live.replayable", &["push"], None),
    ]);
    host.inner.mcp_host.server_host.configure_for_test(
        FakeMultiplexedFactory::new(fake_state.clone()),
        fast_tuning(8),
    );

    // Case A: Non-replayable stream (no cursor) disconnects -> gap_detected = true!
    let b_live = insert_persisted_binding(
        &host,
        "default",
        "live",
        "live.ephemeral",
        "push",
        Map::new(),
        None,
    )
    .await;
    let sub_live: PersistedMcpSubscriptionConfig =
        serde_json::from_value(b_live.spec.config.clone()).unwrap();
    let cancel_live = CancellationToken::new();
    let h_live = tokio::spawn(run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        b_live.spec.binding_id.clone(),
        b_live.generation,
        sub_live,
        cancel_live.clone(),
    ));

    wait_until(Duration::from_secs(3), || {
        fake_state.lock().unwrap().opened_streams.len() == 1
    })
    .await;
    let sid_live = fake_state.lock().unwrap().opened_streams[0].stream_id;
    send_frame(
        &fake_state,
        sid_live,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: None,
            truncated: false,
            heartbeat_ms: Some(1000),
        }),
    );
    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let bid = b_live.spec.binding_id.clone();
        async move { get_binding(&host, "default", &bid).await.spec.status == BindingStatus::Active }
    })
    .await;

    send_frame(
        &fake_state,
        sid_live,
        FakeStreamFrame::Err(StreamReadError::ConnectionLost {
            summary: "live server process exited".to_owned(),
            kind: None,
        }),
    );
    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let bid = b_live.spec.binding_id.clone();
        async move { get_binding(&host, "default", &bid).await.gap_detected }
    })
    .await;
    cancel_live.cancel();
    h_live.await.unwrap();

    // Case B: CursorExpired on open_stream -> gap_detected = true, cursor preserved!
    fake_state
        .lock()
        .unwrap()
        .next_open_errors
        .push_back(EventTransportError::CursorExpired {
            summary: "cursor out of replay window".to_owned(),
        });
    let b_expired = insert_persisted_binding(
        &host,
        "default",
        "live",
        "live.replayable",
        "push",
        Map::new(),
        Some("old-expired-cursor"),
    )
    .await;
    let sub_exp: PersistedMcpSubscriptionConfig =
        serde_json::from_value(b_expired.spec.config.clone()).unwrap();
    let cancel_exp = CancellationToken::new();
    let h_exp = tokio::spawn(run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        b_expired.spec.binding_id.clone(),
        b_expired.generation,
        sub_exp,
        cancel_exp,
    ));
    h_exp.await.unwrap();

    let after_exp = get_binding(&host, "default", &b_expired.spec.binding_id).await;
    assert_eq!(after_exp.spec.status, BindingStatus::Degraded);
    assert!(after_exp.gap_detected);
    assert_eq!(
        after_exp.remote_checkpoint.as_deref(),
        Some("old-expired-cursor"),
        "out-of-window error must not silently reset persisted cursor"
    );
}

// ---------------------------------------------------------------------------
// 7. Upgrade & persisted mode recovery + standard source without io.holon.consumption
//    + exclusive source guardrail + real uxc_mcp single-stream & uxc#517 block
// ---------------------------------------------------------------------------

struct ScriptedHttpServerState {
    descriptors: Vec<Value>,
    poll_calls: AtomicUsize,
    stream_calls: AtomicUsize,
    last_poll_cursor: Mutex<Option<String>>,
    last_stream_cursor: Mutex<Option<String>>,
    hold_stream_open: Arc<Notify>,
    stream_opened: Arc<Notify>,
}

async fn handle_scripted_http_mcp(
    State(state): State<Arc<ScriptedHttpServerState>>,
    Json(rpc): Json<Value>,
) -> Response {
    let id = rpc["id"].clone();
    let method = rpc["method"].as_str().unwrap_or("");
    match method {
        "server/discover" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": { (EVENTS_EXTENSION): {} }
                },
                "serverInfo": { "name": "scripted-mode-mcp", "version": "1.0.0" }
            }
        }))
        .into_response(),
        "events/list" => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "events": state.descriptors,
                "nextCursor": null
            }
        }))
        .into_response(),
        "events/poll" => {
            state.poll_calls.fetch_add(1, Ordering::AcqRel);
            *state.last_poll_cursor.lock().unwrap() =
                rpc["params"]["cursor"].as_str().map(str::to_owned);
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "events": [{
                        "eventId": "poll-ev-1",
                        "name": rpc["params"]["name"].as_str().unwrap_or("demo.events"),
                        "timestamp": "2026-12-18T17:00:00Z",
                        "data": { "via": "poll" },
                        "cursor": "poll-cur-8"
                    }],
                    "cursor": "poll-cur-8",
                    "hasMore": false,
                    "nextPollMs": 60000
                }
            }))
            .into_response()
        }
        "events/stream" => {
            state.stream_calls.fetch_add(1, Ordering::AcqRel);
            *state.last_stream_cursor.lock().unwrap() =
                rpc["params"]["cursor"].as_str().map(str::to_owned);
            let event_name = rpc["params"]["name"]
                .as_str()
                .unwrap_or("demo.events")
                .to_owned();
            let active = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/active",
                "params": {
                    "cursor": "stream-cur-10",
                    "truncated": false,
                    "heartbeatMs": 30000,
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id }
                }
            });
            let ev = json!({
                "jsonrpc": "2.0",
                "method": "notifications/events/event",
                "params": {
                    "eventId": "push-ev-1",
                    "name": event_name,
                    "timestamp": "2026-12-18T17:00:00Z",
                    "data": { "via": "push" },
                    "cursor": "stream-cur-11",
                    "_meta": { "io.modelcontextprotocol/subscriptionId": id }
                }
            });
            let body = format!("data: {active}\n\ndata: {ev}\n\n");
            state.stream_opened.notify_waiters();
            let (tx, mut rx) =
                mpsc::unbounded_channel::<Result<axum::body::Bytes, std::io::Error>>();
            let _ = tx.send(Ok(axum::body::Bytes::from(body)));
            let hold = state.hold_stream_open.clone();
            tokio::spawn(async move {
                hold.notified().await;
                drop(tx);
            });
            let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
            let stream_body = axum::body::Body::from_stream(stream);
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/event-stream")],
                stream_body,
            )
                .into_response()
        }
        _ => Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": "method not found" }
        }))
        .into_response(),
    }
}

async fn start_scripted_http(
    descriptors: Vec<Value>,
) -> (String, Arc<ScriptedHttpServerState>, JoinHandle<()>) {
    let state = Arc::new(ScriptedHttpServerState {
        descriptors,
        poll_calls: AtomicUsize::new(0),
        stream_calls: AtomicUsize::new(0),
        last_poll_cursor: Mutex::new(None),
        last_stream_cursor: Mutex::new(None),
        hold_stream_open: Arc::new(Notify::new()),
        stream_opened: Arc::new(Notify::new()),
    });
    let app = Router::new()
        .route("/mcp", post(handle_scripted_http_mcp))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, state, handle)
}

#[tokio::test]
async fn persisted_upgrade_modes_fail_closed_preserve_cursor_and_real_uxc_push_works() {
    // Server advertising dual-mode ["push", "poll"] WITHOUT io.holon.consumption (standard replayable source).
    let (dual_url, dual_state, dual_task) = start_scripted_http(vec![json!({
        "name": "demo.events",
        "delivery": ["push", "poll"]
    })])
    .await;
    // Server advertising push-only ["push"] (dropped poll).
    let (push_only_url, push_only_state, push_only_task) = start_scripted_http(vec![json!({
        "name": "demo.events",
        "delivery": ["push"]
    })])
    .await;
    // Server advertising poll-only ["poll"] (dropped push/stream).
    let (poll_only_url, poll_only_state, poll_only_task) = start_scripted_http(vec![json!({
        "name": "demo.events",
        "delivery": ["poll"]
    })])
    .await;

    let home: TempDir = tempdir().unwrap();
    write_config(
        home.path(),
        json!({
            "instances": {
                "dual": {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": dual_url
                },
                "push-only": {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": push_only_url
                },
                "poll-only": {
                    "enabled": true,
                    "transport": "streamable_http",
                    "url": poll_only_url
                }
            },
            "bindings": [
                {
                    "agent_id": "default",
                    "connector_id": "dual",
                    "events": [{ "event_name": "demo.events" }],
                    "tools": []
                },
                {
                    "agent_id": "default",
                    "connector_id": "push-only",
                    "events": [{ "event_name": "demo.events" }],
                    "tools": []
                },
                {
                    "agent_id": "default",
                    "connector_id": "poll-only",
                    "events": [{ "event_name": "demo.events" }],
                    "tools": []
                }
            ]
        }),
    );

    let host = build_host(home.path());

    // 1) Legacy persisted "poll" on upgraded dual-mode ["push", "poll"] server:
    //    MUST remain on "poll", resume from "poll-cur-7", never call events/stream!
    let mut poll_args = Map::new();
    poll_args.insert("case".to_owned(), json!("legacy-poll-on-dual"));
    let legacy_poll = insert_persisted_binding(
        &host,
        "default",
        "dual",
        "demo.events",
        "poll",
        poll_args.clone(),
        Some("poll-cur-7"),
    )
    .await;
    let cancel_lp = CancellationToken::new();
    let h_lp = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        legacy_poll.clone(),
        cancel_lp.clone(),
    ));
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let bid = legacy_poll.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("poll-cur-8")
        }
    })
    .await;
    assert_eq!(dual_state.poll_calls.load(Ordering::Acquire), 1);
    assert_eq!(dual_state.stream_calls.load(Ordering::Acquire), 0);
    assert_eq!(
        dual_state.last_poll_cursor.lock().unwrap().as_deref(),
        Some("poll-cur-7")
    );
    // Idempotent add_subscription with delivery=None (Auto) preserves active "poll" mode!
    let readded = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "demo.events".to_owned(),
                connector_id: Some("dual".to_owned()),
                arguments: poll_args,
                delivery: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(readded.delivery_mode, "poll");
    cancel_lp.cancel();
    h_lp.await.unwrap();
    host.mcp_remove_subscription("default", &legacy_poll.spec.binding_id)
        .await
        .unwrap();

    // 2) Legacy persisted "stream" on upgraded push-only ["push"] server (using REAL UxcEventServerFactory!):
    //    Connects over real uxc_mcp events/stream, resumes from "stream-cur-3", commits "push-ev-1"!
    let mut stream_args = Map::new();
    stream_args.insert("case".to_owned(), json!("legacy-stream-on-push"));
    let legacy_stream = insert_persisted_binding(
        &host,
        "default",
        "push-only",
        "demo.events",
        "stream",
        stream_args,
        Some("stream-cur-3"),
    )
    .await;
    let cancel_ls = CancellationToken::new();
    let h_ls = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        legacy_stream.clone(),
        cancel_ls.clone(),
    ));
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let bid = legacy_stream.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("stream-cur-11")
        }
    })
    .await;
    assert_eq!(push_only_state.stream_calls.load(Ordering::Acquire), 1);
    assert_eq!(push_only_state.poll_calls.load(Ordering::Acquire), 0);
    assert_eq!(
        push_only_state
            .last_stream_cursor
            .lock()
            .unwrap()
            .as_deref(),
        Some("stream-cur-3")
    );
    assert_eq!(
        entry_count(&host, "default", &legacy_stream.spec.binding_id).await,
        1
    );

    // 2b) On stateless Streamable HTTP, a 2nd concurrent stream works cleanly within the
    //     same McpServerHost instance while stdio child-process multiplexing explicitly
    //     reports `MultiplexingUnavailable` until `holon-run/uxc#517` lands.
    let mut second_args = Map::new();
    second_args.insert("case".to_owned(), json!("second-concurrent-uxc"));
    let second_stream = insert_persisted_binding(
        &host,
        "default",
        "push-only",
        "demo.events",
        "push",
        second_args,
        None,
    )
    .await;
    let cancel_s2 = CancellationToken::new();
    let h_s2 = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        second_stream.clone(),
        cancel_s2.clone(),
    ));
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let bid = second_stream.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("stream-cur-11")
        }
    })
    .await;
    assert_eq!(push_only_state.stream_calls.load(Ordering::Acquire), 2);
    assert_eq!(
        host.inner.mcp_host.server_host.snapshot().active_instances[0].ref_count,
        2
    );

    cancel_s2.cancel();
    cancel_ls.cancel();
    push_only_state.hold_stream_open.notify_waiters();
    h_s2.await.unwrap();
    h_ls.await.unwrap();

    // 3) Persisted "poll" when server dropped poll (push-only):
    //    Fails explicitly (InvalidConfiguration), preserves cursor, NEVER calls events/stream!
    let mut dropped_poll_args = Map::new();
    dropped_poll_args.insert("case".to_owned(), json!("dropped-poll"));
    let dropped_poll = insert_persisted_binding(
        &host,
        "default",
        "push-only",
        "demo.events",
        "poll",
        dropped_poll_args,
        Some("keep-poll-cursor-42"),
    )
    .await;
    let before_stream_calls = push_only_state.stream_calls.load(Ordering::Acquire);
    let h_dp = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        dropped_poll.clone(),
        CancellationToken::new(),
    ));
    h_dp.await.unwrap();
    let after_dp = get_binding(&host, "default", &dropped_poll.spec.binding_id).await;
    assert_eq!(after_dp.spec.status, BindingStatus::Degraded);
    let dp_diag = host
        .mcp_subscription_diagnostics("default", Some(&dropped_poll.spec.binding_id))
        .await
        .unwrap();
    assert_eq!(
        dp_diag[0].diagnosis.reason_code,
        crate::mcp::McpSubscriptionReasonCode::InvalidConfiguration
    );
    assert_eq!(
        after_dp.remote_checkpoint.as_deref(),
        Some("keep-poll-cursor-42"),
        "unavailable persisted poll mode must preserve cursor"
    );
    assert_eq!(
        push_only_state.stream_calls.load(Ordering::Acquire),
        before_stream_calls,
        "unavailable persisted poll mode must never fall back to push/stream"
    );

    // 4) Persisted "stream" when server dropped streaming (poll-only):
    //    Fails explicitly (InvalidConfiguration), preserves cursor, NEVER calls events/poll!
    let mut dropped_stream_args = Map::new();
    dropped_stream_args.insert("case".to_owned(), json!("dropped-stream"));
    let dropped_stream = insert_persisted_binding(
        &host,
        "default",
        "poll-only",
        "demo.events",
        "stream",
        dropped_stream_args,
        Some("keep-stream-cursor-99"),
    )
    .await;
    let h_ds = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        dropped_stream.clone(),
        CancellationToken::new(),
    ));
    h_ds.await.unwrap();
    let after_ds = get_binding(&host, "default", &dropped_stream.spec.binding_id).await;
    assert_eq!(after_ds.spec.status, BindingStatus::Degraded);
    let ds_diag = host
        .mcp_subscription_diagnostics("default", Some(&dropped_stream.spec.binding_id))
        .await
        .unwrap();
    assert_eq!(
        ds_diag[0].diagnosis.reason_code,
        crate::mcp::McpSubscriptionReasonCode::InvalidConfiguration
    );
    assert_eq!(
        after_ds.remote_checkpoint.as_deref(),
        Some("keep-stream-cursor-99"),
        "unavailable persisted stream mode must preserve cursor"
    );
    assert_eq!(
        poll_only_state.poll_calls.load(Ordering::Acquire),
        0,
        "unavailable persisted stream mode must never fall back to poll"
    );

    // 5) New Auto binding on dual-mode standard source (no io.holon.consumption required!) selects "push".
    let mut new_auto_args = Map::new();
    new_auto_args.insert("case".to_owned(), json!("new-auto-dual"));
    let added = host
        .mcp_add_subscription(
            "default",
            McpSubscriptionAddRequest {
                event_name: "demo.events".to_owned(),
                connector_id: Some("dual".to_owned()),
                arguments: new_auto_args,
                delivery: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(added.delivery_mode, "push");
    dual_state.hold_stream_open.notify_waiters();
    host.shutdown_mcp_host().await;
    dual_task.abort();
    push_only_task.abort();
    poll_only_task.abort();
}

#[test]
fn exclusive_sources_cannot_bypass_into_hosted_push_worker() {
    let discovery = EventServerDiscovery {
        events_capable: true,
        server_name: Some("telegram-mcp".to_owned()),
        server_version: Some("1.0.0".to_owned()),
    };

    // Case 1: Declared exclusive_single_consumer descriptor is rejected.
    let excl_desc = descriptor(
        "telegram.bot.updates",
        &["push"],
        Some(json!({
            "io.holon.consumption": {
                "schemaVersion": 1,
                "mode": "exclusive_single_consumer",
                "recovery": "offset"
            }
        })),
    );
    let generic_inst = ConnectorInstanceConfigFile {
        enabled: true,
        description: None,
        transport: ConnectorTransportConfigFile::Stdio {
            program: "custom-mcp".to_owned(),
            args: vec![],
        },
        credential_profile: None,
        env: Default::default(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let sub_cfg = PersistedMcpSubscriptionConfig {
        connector_id: "tg".to_owned(),
        event_name: "telegram.bot.updates".to_owned(),
        arguments: Map::new(),
        delivery_mode: "push".to_owned(),
        retire_on_terminal: false,
        expires_at: None,
        filters: None,
        exclusive: None,
    };
    let err =
        verify_hosted_descriptor(&discovery, &[excl_desc], &generic_inst, &sub_cfg).unwrap_err();
    assert!(err.contains("exclusive single-consumer"));

    // Case 2: Known exclusive provider missing io.holon.consumption fails closed.
    let known_tg_inst = ConnectorInstanceConfigFile {
        transport: ConnectorTransportConfigFile::Stdio {
            program: "agentinbox-telegram-mcp".to_owned(),
            args: vec![],
        },
        ..generic_inst
    };
    let undeclared_desc = descriptor("telegram.bot.updates", &["push"], None);
    let err = verify_hosted_descriptor(&discovery, &[undeclared_desc], &known_tg_inst, &sub_cfg)
        .unwrap_err();
    assert!(err.contains("io.holon.consumption"));
}

// ---------------------------------------------------------------------------
// 8. Poll multiplexing via McpServerHost (REAL stdio subprocess, NO uxc#517 needed):
//    10 same-boundary bindings = 1 process, 1 connection, 10 independent events/poll,
//    0 streams, NOT shared_poll, independent cursors/commits, cancel 1, release on last.
// ---------------------------------------------------------------------------

const CONTROLLED_POLL_ONLY_STDIO_MCP_PY: &str = r#"#!/usr/bin/env python3
import json
import os
import sys

LOG_PATH = os.environ["HOSTED_POLL_LOG"]

def log_entry(entry):
    entry["pid"] = os.getpid()
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, sort_keys=True) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params") or {}
    if req_id is None:
        continue
    if method == "initialize":
        log_entry({"method": "initialize"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2026-07-28",
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-poll-only-mcp", "version": "1.0.0"}
            }
        })
    elif method == "server/discover":
        log_entry({"method": "server/discover"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-poll-only-mcp", "version": "1.0.0"}
            }
        })
    elif method == "events/list":
        log_entry({"method": "events/list"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [
                    {"name": "demo.repo.poll", "delivery": ["poll"]},
                    {"name": "demo.pr.poll", "delivery": ["poll"]}
                ],
                "nextCursor": None
            }
        })
    elif method == "events/poll":
        name = params.get("name", "")
        args = params.get("arguments") or {}
        cursor = params.get("cursor")
        item_idx = args.get("item")
        next_cursor = f"next-{item_idx}"
        log_entry({
            "method": "events/poll",
            "name": name,
            "item": item_idx,
            "cursor": cursor
        })
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [{
                    "eventId": f"poll-ev-{item_idx}-{cursor}",
                    "name": name,
                    "timestamp": "2026-12-18T18:00:00Z",
                    "data": {"item": item_idx, "prevCursor": cursor},
                    "cursor": next_cursor
                }],
                "cursor": next_cursor,
                "hasMore": False,
                "nextPollMs": 60000
            }
        })
    elif method == "events/stream":
        log_entry({"method": "events/stream"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": "stream not supported"}
        })
    else:
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": f"unsupported {method}"}
        })
"#;

async fn run_bounded_stdio_test<F: std::future::Future<Output = ()>>(name: &str, fut: F) {
    tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .unwrap_or_else(|_| panic!("real stdio test `{name}` exceeded 30s timeout"));
}

#[tokio::test]
async fn hosted_poll_ten_bindings_real_stdio_server_one_process_one_connection_ten_polls_zero_streams(
) {
    run_bounded_stdio_test(
        "hosted_poll_ten_bindings_real_stdio_server_one_process_one_connection_ten_polls_zero_streams",
        async {
            let home = tempdir().unwrap();
    let script_path = home.path().join("controlled-poll-only-mcp.py");
    let log_path = home.path().join("poll-wire.jsonl");
    std::fs::write(&script_path, CONTROLLED_POLL_ONLY_STDIO_MCP_PY).unwrap();
    write_credentials(home.path(), &[("cred-poll", "poll-secret-value-redacted")]);
    write_config(
        home.path(),
        json!({
            "instances": {
                "poll-srv": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "python3",
                    "args": ["-u", script_path.to_string_lossy()],
                    "credential_profile": "cred-poll",
                    "env": {
                        "HOSTED_POLL_LOG": log_path.to_string_lossy(),
                        "API_TOKEN": "{{secret}}"
                    },
                    "min_poll_interval_ms": 60000
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "poll-srv",
                "events": [
                    { "event_name": "demo.repo.poll", "allowed_delivery": ["poll"] },
                    { "event_name": "demo.pr.poll", "allowed_delivery": ["poll"] }
                ],
                "tools": []
            }]
        }),
    );

    // Uses REAL UxcEventServerFactory (`uxc_mcp::McpClient`) over real stdio — NO test double!
    let host = build_host(home.path());

    let mut bindings = Vec::new();
    for i in 0..10u64 {
        let event_name = if i % 2 == 0 {
            "demo.repo.poll"
        } else {
            "demo.pr.poll"
        };
        let mut args = Map::new();
        args.insert("item".to_owned(), json!(i));
        let init_cursor = format!("init-{i}");
        let binding = insert_persisted_binding(
            &host,
            "default",
            "poll-srv",
            event_name,
            "poll",
            args,
            Some(&init_cursor),
        )
        .await;
        // Verify mutual exclusion: this standard poll-only server must NOT be admitted by legacy shared_poll!
        assert!(
            super::super::replayable_stream::admit(&host, &binding).is_none(),
            "poll-only controlled server must run on McpServerHost, not legacy shared_poll"
        );
        bindings.push(binding);
    }

    // Launch all 10 bindings concurrently through the real RuntimeHost subscription worker path.
    let mut cancels = Vec::new();
    let mut handles = Vec::new();
    for binding in &bindings {
        let cancel = CancellationToken::new();
        let handle = tokio::spawn(super::super::run_subscription_worker(
            host.clone(),
            binding.clone(),
            cancel.clone(),
        ));
        cancels.push(cancel);
        handles.push(handle);
    }

    // Wait for all 10 bindings to complete one independent poll page and commit their own cursors.
    wait_until_async(Duration::from_secs(15), || {
        let host = host.clone();
        let bids: Vec<String> = bindings.iter().map(|b| b.spec.binding_id.clone()).collect();
        async move {
            for (idx, bid) in bids.iter().enumerate() {
                if get_binding(&host, "default", bid)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    != Some(format!("next-{idx}").as_str())
                {
                    return false;
                }
            }
            true
        }
    })
    .await;

    // Inspect real subprocess JSONL log: 1 process, 1 connection, 10 independent events/poll, 0 streams!
    let log_raw = std::fs::read_to_string(&log_path).unwrap();
    let records: Vec<Value> = log_raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let pids: std::collections::BTreeSet<i64> =
        records.iter().filter_map(|r| r["pid"].as_i64()).collect();
    let poll_records: Vec<&Value> = records
        .iter()
        .filter(|r| r["method"] == "events/poll")
        .collect();
    let stream_records: Vec<&Value> = records
        .iter()
        .filter(|r| r["method"] == "events/stream")
        .collect();
    let handshake_records: Vec<&Value> = records
        .iter()
        .filter(|r| r["method"] == "initialize" || r["method"] == "server/discover")
        .collect();

    assert_eq!(
        pids.len(),
        1,
        "10 same-boundary Poll bindings must share 1 process"
    );
    assert_eq!(
        handshake_records.len(),
        1,
        "10 concurrent Poll bindings must share 1 connection/handshake"
    );
    assert_eq!(
        poll_records.len(),
        10,
        "10 bindings must issue 10 independent events/poll requests without coalescing"
    );
    assert_eq!(
        stream_records.len(),
        0,
        "Poll-only server must open 0 events/stream streams"
    );

    // Verify each binding sent its OWN distinct initial cursor (`init-i`) and committed 1 independent entry.
    for (idx, binding) in bindings.iter().enumerate() {
        let matching: Vec<&&Value> = poll_records
            .iter()
            .filter(|r| r["item"] == json!(idx as u64))
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(
            matching[0]["cursor"].as_str(),
            Some(format!("init-{idx}").as_str())
        );
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            1
        );
    }

    let snap = host.inner.mcp_host.server_host.snapshot();
    assert_eq!(snap.active_instances.len(), 1);
    assert_eq!(snap.active_instances[0].ref_count, 10);
    assert_eq!(snap.total_connects, 1);
    assert_eq!(snap.total_closes, 0);
    assert!(!snap.active_instances[0].short_id.contains("poll-secret"));

    // Cancel binding #0: peers #1..#9 remain attached on the same live process/connection.
    cancels[0].cancel();
    handles.remove(0).await.unwrap();
    let snap_after_one = host.inner.mcp_host.server_host.snapshot();
    assert_eq!(snap_after_one.active_instances.len(), 1);
    assert_eq!(snap_after_one.active_instances[0].ref_count, 9);
    assert_eq!(snap_after_one.total_closes, 0);

    // Cancel remaining 9 bindings: last cancel cleanly releases and closes the subprocess!
    for cancel in cancels.iter().skip(1) {
        cancel.cancel();
    }
    for handle in handles {
        handle.await.unwrap();
    }
    let snap_final = host.inner.mcp_host.server_host.snapshot();
    assert!(snap_final.active_instances.is_empty());
    assert_eq!(snap_final.total_connects, 1);
    assert_eq!(snap_final.total_closes, 1);
    assert!(host.mcp_list_sessions().await.is_empty());
        },
    )
    .await;
}

#[tokio::test]
async fn hosted_poll_late_response_after_revocation_and_rotation_fenced_and_crash_recovers_independent_cursors(
) {
    // Part A: Grant revocation while `events/poll` is in flight fences the late response!
    {
        let home = tempdir().unwrap();
        write_credentials(home.path(), &[("cred-p", "secret-poll-v1")]);
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh-poll": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-poll-mcp",
                        "credential_profile": "cred-p",
                        "env": { "TOKEN": "{{secret}}" },
                        "min_poll_interval_ms": 50
                    }
                },
                "bindings": [{
                    "agent_id": "default",
                    "connector_id": "gh-poll",
                    "events": [{ "event_name": "demo.poll", "allowed_delivery": ["poll"] }],
                    "tools": []
                }]
            }),
        );
        let host = build_host(home.path());
        let fake_state = FakeServerState::new(vec![descriptor("demo.poll", &["poll"], None)]);
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        fake_state.lock().unwrap().poll_barrier = Some(Arc::new(PollBarrier {
            target_event: "demo.poll".to_owned(),
            entered: entered.clone(),
            release: release.clone(),
            armed: AtomicBool::new(true),
        }));
        host.inner.mcp_host.server_host.configure_for_test(
            FakeMultiplexedFactory::new(fake_state.clone()),
            fast_tuning(8),
        );

        let binding = insert_persisted_binding(
            &host,
            "default",
            "gh-poll",
            "demo.poll",
            "poll",
            Map::new(),
            Some("poll-c1"),
        )
        .await;
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(super::super::run_subscription_worker(
            host.clone(),
            binding.clone(),
            cancel.clone(),
        ));

        // Wait until `events/poll` is in flight inside the server, then revoke grant!
        entered.notified().await;
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh-poll": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-poll-mcp",
                        "credential_profile": "cred-p",
                        "env": { "TOKEN": "{{secret}}" },
                        "min_poll_interval_ms": 50
                    }
                },
                "bindings": []
            }),
        );
        release.notify_waiters();
        worker.await.unwrap();

        let after = get_binding(&host, "default", &binding.spec.binding_id).await;
        assert_eq!(after.spec.status, BindingStatus::Paused);
        assert_eq!(
            after.stop_reason,
            Some(BindingStopReason::AuthorizationRevoked)
        );
        assert_eq!(
            after.remote_checkpoint.as_deref(),
            Some("poll-c1"),
            "late poll response after revocation must not advance cursor"
        );
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            0,
            "late poll response after revocation must not enter inbox"
        );
        assert_eq!(fake_state.lock().unwrap().opened_streams.len(), 0);
    }

    // Part B: Credential rotation during in-flight poll fences stale page & rebinds cleanly;
    //         shared ConnectionLost triggers unified reconnect & independent cursor recovery!
    {
        let home = tempdir().unwrap();
        write_credentials(home.path(), &[("cred-p", "secret-poll-v1")]);
        write_config(
            home.path(),
            json!({
                "instances": {
                    "gh-poll": {
                        "enabled": true,
                        "transport": "stdio",
                        "program": "fake-poll-mcp",
                        "credential_profile": "cred-p",
                        "env": { "TOKEN": "{{secret}}" },
                        "min_poll_interval_ms": 60000
                    }
                },
                "bindings": [{
                    "agent_id": "default",
                    "connector_id": "gh-poll",
                    "events": [{ "event_name": "demo.poll", "allowed_delivery": ["poll"] }],
                    "tools": []
                }]
            }),
        );
        let host = build_host(home.path());
        let fake_state = FakeServerState::new(vec![descriptor("demo.poll", &["poll"], None)]);
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        fake_state.lock().unwrap().poll_barrier = Some(Arc::new(PollBarrier {
            target_event: "demo.poll".to_owned(),
            entered: entered.clone(),
            release: release.clone(),
            armed: AtomicBool::new(true),
        }));
        host.inner.mcp_host.server_host.configure_for_test(
            FakeMultiplexedFactory::new(fake_state.clone()),
            fast_tuning(8),
        );

        let binding = insert_persisted_binding(
            &host,
            "default",
            "gh-poll",
            "demo.poll",
            "poll",
            Map::new(),
            Some("rot-p1"),
        )
        .await;
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(super::super::run_subscription_worker(
            host.clone(),
            binding.clone(),
            cancel.clone(),
        ));

        // Rotate credential while poll #1 is in flight -> poll #1 response must be fenced,
        // old instance closed, new instance connected (`connect_count == 2`) and polls from `rot-p1`!
        entered.notified().await;
        write_credentials(home.path(), &[("cred-p", "secret-poll-v2")]);
        release.notify_waiters();

        wait_until_async(Duration::from_secs(5), || {
            let host = host.clone();
            let bid = binding.spec.binding_id.clone();
            async move {
                get_binding(&host, "default", &bid)
                    .await
                    .remote_checkpoint
                    .as_deref()
                    == Some("poll-next-rot-p1")
            }
        })
        .await;
        {
            let guard = fake_state.lock().unwrap();
            assert_eq!(guard.connect_count, 2);
            assert_eq!(guard.close_count, 1);
            assert_eq!(guard.poll_calls.len(), 2);
            assert_eq!(guard.poll_calls[0].conn_id, 1);
            assert_eq!(guard.poll_calls[1].conn_id, 2);
            assert_eq!(guard.poll_calls[1].cursor.as_deref(), Some("rot-p1"));
            assert_eq!(guard.opened_streams.len(), 0);
        }
        assert_eq!(
            entry_count(&host, "default", &binding.spec.binding_id).await,
            1
        );

        cancel.cancel();
        worker.await.unwrap();
        assert_eq!(fake_state.lock().unwrap().close_count, 2);
    }
}

// ---------------------------------------------------------------------------
// 9. Real stdio `uxc-mcp` stream lifecycle regressions (B2, B3, B4):
//    - Terminated/EOF returns primary McpClient (same PID) & dead process restarts (new PID)
//    - Cancelling a slow `open_stream` never kills the shared stdio process for peers
//    - Second concurrent stdio stream degrades recoverably (not InvalidConfiguration / Stop)
//      and immediately takes over on the same PID when the first stream releases.
// ---------------------------------------------------------------------------

const CONTROLLED_PUSH_STDIO_MCP_PY: &str = r#"#!/usr/bin/env python3
import json
import os
import sys
import time

LOG_PATH = os.environ["HOSTED_PUSH_LOG"]
MODE = os.environ.get("HOSTED_PUSH_MODE", "normal")

def log_entry(entry):
    entry["pid"] = os.getpid()
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, sort_keys=True) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def notify(method, sub_id, extra):
    params = dict(extra)
    params["_meta"] = {"io.modelcontextprotocol/subscriptionId": sub_id}
    send({"jsonrpc": "2.0", "method": method, "params": params})

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params") or {}
    if req_id is None:
        if method == "notifications/cancelled":
            cancelled_id = params.get("requestId")
            log_entry({"method": "notifications/cancelled", "requestId": cancelled_id})
            if cancelled_id is not None:
                send({"jsonrpc": "2.0", "id": cancelled_id, "result": {}})
        continue
    if method == "initialize":
        log_entry({"method": "initialize"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2026-07-28",
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-push-mcp", "version": "1.0.0"}
            }
        })
    elif method == "server/discover":
        log_entry({"method": "server/discover"})
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "extensions": {"io.modelcontextprotocol/events": {}}
                },
                "serverInfo": {"name": "controlled-push-mcp", "version": "1.0.0"}
            }
        })
    elif method == "events/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "events": [{"name": "demo.push", "delivery": ["push"]}],
                "nextCursor": None
            }
        })
    elif method == "events/stream":
        cursor = params.get("cursor")
        args = params.get("arguments") or {}
        item = args.get("item", 0)
        log_entry({"method": "events/stream", "cursor": cursor, "item": item, "slow_open": bool(args.get("slow_open"))})
        # Workaround for upstream bug in pinned uxc-mcp (8c94b2a)
        # `events_stream.rs:346` (`pop_stream_pending().is_none()` pops & drops
        # the first notification in a stdio drain batch): emit a valid no-op
        # SEP-3415 heartbeat (`cursor: null`) ahead of `active` so both pinned
        # 8c94b2a and fixed uxc#517 deliver `active` and subsequent frames.
        if MODE == "terminate_then_exit":
            if cursor is None:
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/active", req_id, {"cursor": None, "truncated": False})
                time.sleep(0.06)
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/event", req_id, {
                    "eventId": "ev-1",
                    "name": "demo.push",
                    "timestamp": "2026-12-18T18:00:00Z",
                    "data": {"seq": 1},
                    "cursor": "c1",
                })
                time.sleep(0.12)
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/terminated", req_id, {})
                send({"jsonrpc": "2.0", "id": req_id, "result": {}})
            elif cursor == "c1":
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/active", req_id, {"cursor": "c1", "truncated": False})
                time.sleep(0.06)
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/event", req_id, {
                    "eventId": "ev-2",
                    "name": "demo.push",
                    "timestamp": "2026-12-18T18:00:01Z",
                    "data": {"seq": 2},
                    "cursor": "c2",
                })
                time.sleep(0.12)
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/terminated", req_id, {})
                send({"jsonrpc": "2.0", "id": req_id, "result": {}})
                # Exit right after terminating the stream so the next open hits a dead process.
                sys.exit(0)
            else:
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/active", req_id, {"cursor": cursor, "truncated": False})
                time.sleep(0.06)
                notify("notifications/events/heartbeat", req_id, {"cursor": None})
                notify("notifications/events/event", req_id, {
                    "eventId": "ev-3",
                    "name": "demo.push",
                    "timestamp": "2026-12-18T18:00:02Z",
                    "data": {"seq": 3},
                    "cursor": "c3",
                })
        elif MODE == "slow_open":
            if args.get("slow_open"):
                time.sleep(0.35)
            notify("notifications/events/heartbeat", req_id, {"cursor": None})
            notify("notifications/events/active", req_id, {"cursor": cursor, "truncated": False})
            notify("notifications/events/event", req_id, {
                "eventId": f"ev-{item}",
                "name": "demo.push",
                "timestamp": "2026-12-18T18:00:00Z",
                "data": {"item": item},
                "cursor": f"cur-{item}",
            })
        else:
            notify("notifications/events/heartbeat", req_id, {"cursor": None})
            notify("notifications/events/active", req_id, {"cursor": cursor, "truncated": False})
            notify("notifications/events/event", req_id, {
                "eventId": f"ev-{item}",
                "name": "demo.push",
                "timestamp": "2026-12-18T18:00:00Z",
                "data": {"item": item},
                "cursor": f"cur-{item}",
            })
    else:
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": f"unsupported {method}"}
        })
"#;

#[tokio::test]
async fn real_stdio_stream_terminated_returns_primary_client_and_restarts_after_exit() {
    run_bounded_stdio_test(
        "real_stdio_stream_terminated_returns_primary_client_and_restarts_after_exit",
        async {
            let home = tempdir().unwrap();
    let script_path = home.path().join("controlled-push-mcp.py");
    let log_path = home.path().join("push-b2.jsonl");
    std::fs::write(&script_path, CONTROLLED_PUSH_STDIO_MCP_PY).unwrap();
    write_config(
        home.path(),
        json!({
            "instances": {
                "push-srv": {
                    "enabled": true,
                    "transport": "stdio",
                    "program": "python3",
                    "args": ["-u", script_path.to_string_lossy()],
                    "request_timeout_ms": 1000,
                    "env": {
                        "HOSTED_PUSH_LOG": log_path.to_string_lossy(),
                        "HOSTED_PUSH_MODE": "terminate_then_exit"
                    }
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "push-srv",
                "events": [{ "event_name": "demo.push", "allowed_delivery": ["push"] }],
                "tools": []
            }]
        }),
    );

    let host = build_host(home.path());
    host.inner.mcp_host.server_host.configure_for_test(
        Arc::new(uxc_adapter::UxcEventServerFactory),
        fast_tuning(16),
    );

    let binding = insert_persisted_binding(
        &host,
        "default",
        "push-srv",
        "demo.push",
        "push",
        Map::new(),
        None,
    )
    .await;

    let cancel = CancellationToken::new();
    let worker = tokio::spawn(super::super::run_subscription_worker(
        host.clone(),
        binding.clone(),
        cancel.clone(),
    ));

    // Must progress through:
    //  1) c1 -> Terminated (process stays alive -> primary client returned -> same PID)
    //  2) c2 -> Terminated + process exit -> next open_stream gets ConnectionLost -> restart (new PID)
    //  3) c3 committed on new PID!
    wait_until_async(Duration::from_secs(15), || {
        let host = host.clone();
        let bid = binding.spec.binding_id.clone();
        async move {
            get_binding(&host, "default", &bid)
                .await
                .remote_checkpoint
                .as_deref()
                == Some("c3")
        }
    })
    .await;

    assert_eq!(
        entry_count(&host, "default", &binding.spec.binding_id).await,
        3
    );

    let log_raw = std::fs::read_to_string(&log_path).unwrap();
    let records: Vec<Value> = log_raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let stream_opens: Vec<&Value> = records
        .iter()
        .filter(|r| r["method"] == "events/stream")
        .collect();
    assert_eq!(
        stream_opens.len(),
        3,
        "expected 3 stream opens (initial, same-PID reconnect, post-exit restart)"
    );
    assert!(stream_opens[0]["cursor"].is_null());
    assert_eq!(stream_opens[1]["cursor"].as_str(), Some("c1"));
    assert_eq!(stream_opens[2]["cursor"].as_str(), Some("c2"));
    assert_eq!(
        stream_opens[0]["pid"], stream_opens[1]["pid"],
        "Terminated on a live stdio server must return the primary McpClient and reconnect on the same PID"
    );
    assert_ne!(
        stream_opens[1]["pid"], stream_opens[2]["pid"],
        "Exited stdio server must trigger unified instance restart onto a fresh PID"
    );

    cancel.cancel();
    worker.await.unwrap();
    let snap = host.inner.mcp_host.server_host.snapshot();
    assert!(snap.active_instances.is_empty());
    assert_eq!(snap.total_connects, 2);
        },
    )
    .await;
}

#[tokio::test]
async fn real_stdio_open_stream_cancel_safety_preserves_shared_process_for_peer() {
    run_bounded_stdio_test(
        "real_stdio_open_stream_cancel_safety_preserves_shared_process_for_peer",
        async {
            let home = tempdir().unwrap();
            let script_path = home.path().join("controlled-push-slow.py");
            let log_path = home.path().join("push-b3.jsonl");
            std::fs::write(&script_path, CONTROLLED_PUSH_STDIO_MCP_PY).unwrap();
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "push-srv": {
                            "enabled": true,
                            "transport": "stdio",
                            "program": "python3",
                            "args": ["-u", script_path.to_string_lossy()],
                            "request_timeout_ms": 5000,
                            "env": {
                                "HOSTED_PUSH_LOG": log_path.to_string_lossy(),
                                "HOSTED_PUSH_MODE": "slow_open"
                            }
                        }
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "push-srv",
                        "events": [{ "event_name": "demo.push", "allowed_delivery": ["push"] }],
                        "tools": []
                    }]
                }),
            );

            let host = build_host(home.path());
            let mut tuning = fast_tuning(16);
            tuning.idle_release_delay = Duration::from_secs(2);
            host.inner
                .mcp_host
                .server_host
                .configure_for_test(Arc::new(uxc_adapter::UxcEventServerFactory), tuning);

            let mut args1 = Map::new();
            args1.insert("item".to_owned(), json!(1));
            args1.insert("slow_open".to_owned(), json!(true));
            let b1 = insert_persisted_binding(
                &host,
                "default",
                "push-srv",
                "demo.push",
                "push",
                args1,
                None,
            )
            .await;

            let mut args2 = Map::new();
            args2.insert("item".to_owned(), json!(2));
            args2.insert("slow_open".to_owned(), json!(false));
            let b2 = insert_persisted_binding(
                &host,
                "default",
                "push-srv",
                "demo.push",
                "push",
                args2,
                None,
            )
            .await;

            let cancel1 = CancellationToken::new();
            let w1 = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                b1.clone(),
                cancel1.clone(),
            ));

            // Wait until Binding 1's `events/stream` request has reached the child process
            // and `open_event_stream` is mid-await waiting for `notifications/events/active`.
            wait_until_async(Duration::from_secs(10), || {
                let log_path = log_path.clone();
                async move {
                    let Ok(raw) = std::fs::read_to_string(&log_path) else {
                        return false;
                    };
                    raw.lines().any(|line| line.contains("\"slow_open\": true"))
                }
            })
            .await;

            // Cancel Binding 1 right in the middle of `open_stream`, while also starting Binding 2!
            let cancel2 = CancellationToken::new();
            let w2 = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                b2.clone(),
                cancel2.clone(),
            ));
            cancel1.cancel();
            w1.await.unwrap();

            // Binding 2 must succeed on the SAME live stdio process once Binding 1's
            // background open-cleanup finishes returning the primary client.
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = b2.spec.binding_id.clone();
                async move {
                    get_binding(&host, "default", &bid)
                        .await
                        .remote_checkpoint
                        .as_deref()
                        == Some("cur-2")
                }
            })
            .await;

            let log_raw = std::fs::read_to_string(&log_path).unwrap();
            let records: Vec<Value> = log_raw
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect();
            let pids: std::collections::BTreeSet<i64> =
                records.iter().filter_map(|r| r["pid"].as_i64()).collect();
            assert_eq!(
                pids.len(),
                1,
                "cancelling Binding 1 mid-open_stream must NOT kill the shared stdio child process"
            );
            let snap = host.inner.mcp_host.server_host.snapshot();
            assert_eq!(snap.total_connects, 1);

            cancel2.cancel();
            w2.await.unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn real_stdio_second_stream_degrades_recoverably_and_takes_over_when_first_releases() {
    run_bounded_stdio_test(
        "real_stdio_second_stream_degrades_recoverably_and_takes_over_when_first_releases",
        async {
            let home = tempdir().unwrap();
            let script_path = home.path().join("controlled-push-slot.py");
            let log_path = home.path().join("push-b4.jsonl");
            std::fs::write(&script_path, CONTROLLED_PUSH_STDIO_MCP_PY).unwrap();
            write_config(
                home.path(),
                json!({
                    "instances": {
                        "push-srv": {
                            "enabled": true,
                            "transport": "stdio",
                            "program": "python3",
                            "args": ["-u", script_path.to_string_lossy()],
                            "request_timeout_ms": 5000,
                            "env": {
                                "HOSTED_PUSH_LOG": log_path.to_string_lossy(),
                                "HOSTED_PUSH_MODE": "normal"
                            }
                        }
                    },
                    "bindings": [{
                        "agent_id": "default",
                        "connector_id": "push-srv",
                        "events": [{ "event_name": "demo.push", "allowed_delivery": ["push"] }],
                        "tools": []
                    }]
                }),
            );

            let host = build_host(home.path());
            host.inner.mcp_host.server_host.configure_for_test(
                Arc::new(uxc_adapter::UxcEventServerFactory),
                fast_tuning(16),
            );

            let mut args1 = Map::new();
            args1.insert("item".to_owned(), json!(1));
            let b1 = insert_persisted_binding(
                &host,
                "default",
                "push-srv",
                "demo.push",
                "push",
                args1,
                None,
            )
            .await;

            let mut args2 = Map::new();
            args2.insert("item".to_owned(), json!(2));
            let b2 = insert_persisted_binding(
                &host,
                "default",
                "push-srv",
                "demo.push",
                "push",
                args2,
                None,
            )
            .await;

            let cancel1 = CancellationToken::new();
            let w1 = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                b1.clone(),
                cancel1.clone(),
            ));

            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = b1.spec.binding_id.clone();
                async move {
                    let b = get_binding(&host, "default", &bid).await;
                    b.spec.status == BindingStatus::Active
                        && b.remote_checkpoint.as_deref() == Some("cur-1")
                }
            })
            .await;

            // Launch Binding 2 on the same stdio ServerInstanceKey while Binding 1 holds the single uxc-mcp stream slot.
            let cancel2 = CancellationToken::new();
            let w2 = tokio::spawn(super::super::run_subscription_worker(
                host.clone(),
                b2.clone(),
                cancel2.clone(),
            ));

            // Binding 2 must record degraded waiting state (NOT InvalidConfiguration and NOT permanently stopped).
            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = b2.spec.binding_id.clone();
                async move {
                    let b = get_binding(&host, "default", &bid).await;
                    b.spec.status == BindingStatus::Degraded
                        && b.last_error
                            .as_deref()
                            .is_some_and(|msg| msg.contains("uxc#517"))
                }
            })
            .await;
            let b2_bid = b2.spec.binding_id.clone();
            let diag_rows = host
                .with_inbox(move |store| {
                    store.mcp_subscription_diagnostic_rows("default", Some(&b2_bid))
                })
                .await
                .unwrap();
            assert_eq!(diag_rows.len(), 1);
            assert_eq!(
                diag_rows[0].failure_kind, None,
                "single-stream stdio wait must not be misclassified as InvalidConfiguration"
            );
            let snap_waiting = host.inner.mcp_host.server_host.snapshot();
            assert_eq!(snap_waiting.active_instances.len(), 1);
            assert_eq!(snap_waiting.active_instances[0].ref_count, 2);
            assert_eq!(snap_waiting.total_connects, 1);

            // Release Binding 1 -> Binding 2 must wake up and take over immediately on the SAME PID!
            cancel1.cancel();
            w1.await.unwrap();

            wait_until_async(Duration::from_secs(10), || {
                let host = host.clone();
                let bid = b2.spec.binding_id.clone();
                async move {
                    let b = get_binding(&host, "default", &bid).await;
                    b.spec.status == BindingStatus::Active
                        && b.remote_checkpoint.as_deref() == Some("cur-2")
                }
            })
            .await;

            let log_raw = std::fs::read_to_string(&log_path).unwrap();
            let records: Vec<Value> = log_raw
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect();
            let pids: std::collections::BTreeSet<i64> =
                records.iter().filter_map(|r| r["pid"].as_i64()).collect();
            assert_eq!(
                pids.len(),
                1,
                "Binding 2 must recover onto the exact same stdio process once Binding 1 releases"
            );
            assert_eq!(entry_count(&host, "default", &b2.spec.binding_id).await, 1);

            cancel2.cancel();
            w2.await.unwrap();
            let snap_final = host.inner.mcp_host.server_host.snapshot();
            assert!(snap_final.active_instances.is_empty());
            assert_eq!(snap_final.total_connects, 1);
            assert_eq!(snap_final.total_closes, 1);
        },
    )
    .await;
}
