use super::{
    classify_consumption_declaration, uxc_adapter::*, validate_and_derive_source,
    validate_resolve_params, AllowAllAuthorizer, AttachSubscriptionRequest, AuthorizationDecision,
    ConsumptionPath, ExclusiveHostKey, ExclusiveSourceConnection, ExclusiveSourceConnector,
    ExclusiveSourceHostManager, HostLifecycleState, InMemoryStreamProgressStore,
    ResolveSubscriptionRequest, ResolvedSourceSubscription, SourceCollectError, SourceHostConfig,
    SourceHostConnectionSpec, SourceHostError, SourceStopError, StreamBatchCommitRequest,
    StreamCursorTransition, StreamProgressStore, SubscriptionAuthorizer,
};
use async_trait::async_trait;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use tokio::{
    sync::{Barrier, Notify},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    CollectEventsParams, CollectEventsResult, EventDescriptor, EventRecoveryMode,
    McpConnectOptions, McpEndpoint, McpHttpAuth, ResolveEventParams, ResolveEventResult,
};

fn fixture_json(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/exclusive-event-sources")
        .join(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read fixture {}: {err}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|err| panic!("failed to parse fixture {}: {err}", path.display()))
}

fn fast_config() -> SourceHostConfig {
    SourceHostConfig {
        max_events_per_batch: 100,
        max_age_ms: None,
        max_burst_pages: 4,
        initial_retry_backoff: Duration::from_millis(10),
        max_retry_backoff: Duration::from_millis(50),
        backpressure_backoff: Duration::from_millis(10),
        stop_confirm_timeout: Duration::from_millis(150),
        conflict_min_backoff_ms: 15,
    }
}

fn make_resolve_result(
    recovery: &str,
    env: &str,
    kind: &str,
    principal_id: &str,
    stream_id: &str,
    scope_digest: &str,
    intake_args: Value,
) -> ResolveEventResult {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "consumption": {
            "mode": "exclusive_single_consumer",
            "recovery": recovery
        },
        "verifiedUpstream": {
            "environment": env,
            "principalKind": kind,
            "principalId": principal_id
        },
        "stream": {
            "streamId": stream_id,
            "intakeScopeDigest": scope_digest,
            "intakeArguments": intake_args
        },
        "route": {
            "schemaVersion": 1,
            "mode": "match_all"
        }
    }))
    .expect("valid ResolveEventResult")
}

fn make_collect_result(
    stream_id: &str,
    source_event_id: Option<&str>,
    cursor: Option<&str>,
    has_more: bool,
    next_poll_ms: Option<u64>,
) -> CollectEventsResult {
    let events = match source_event_id {
        Some(eid) => vec![json!({
            "sourceEventId": eid,
            "eventType": "message",
            "eligibleDescriptors": ["telegram.bot.updates", "feishu.chat.messages", "feishu.mentions"],
            "timestamp": "2026-12-16T08:10:00Z",
            "routingKeys": { "chat_id": ["-1001001"] },
            "payload": { "ok": true }
        })],
        None => Vec::new(),
    };
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "streamId": stream_id,
        "events": events,
        "cursor": cursor,
        "hasMore": has_more,
        "nextPollMs": next_poll_ms,
        "gap": null
    }))
    .expect("valid CollectEventsResult")
}

#[derive(Clone)]
struct FakeResolvePlan {
    outcome: Result<ResolvedSourceSubscription, SourceHostError>,
    delay: Duration,
    gate: Option<Arc<Notify>>,
    barrier: Option<Arc<Barrier>>,
}

#[derive(Clone)]
enum FakeStopBehavior {
    ImmediateOk,
    FailError,
    HangUntil(Arc<Notify>),
    HangThenErr(Arc<Notify>),
}

type CollectAction = Result<CollectEventsResult, SourceCollectError>;

struct FakePluginState {
    resolve_plans: HashMap<String, FakeResolvePlan>,
    active_consumers: HashMap<ExclusiveHostKey, usize>,
    max_concurrent_consumers: HashMap<ExclusiveHostKey, usize>,
    total_opened_consumers: HashMap<ExclusiveHostKey, usize>,
    total_stopped_consumers: HashMap<ExclusiveHostKey, usize>,
    total_resolve_calls: usize,
    total_collect_calls: usize,
    collect_cursors_seen: HashMap<String, Vec<Option<String>>>,
    scripted_collects: HashMap<String, VecDeque<CollectAction>>,
    stop_behavior: HashMap<ExclusiveHostKey, FakeStopBehavior>,
    open_delay: Duration,
    open_started: Option<Arc<Notify>>,
    open_gate: Option<Arc<Notify>>,
    collect_notify: Arc<Notify>,
    stop_notify: Arc<Notify>,
}

impl Default for FakePluginState {
    fn default() -> Self {
        Self {
            resolve_plans: HashMap::new(),
            active_consumers: HashMap::new(),
            max_concurrent_consumers: HashMap::new(),
            total_opened_consumers: HashMap::new(),
            total_stopped_consumers: HashMap::new(),
            total_resolve_calls: 0,
            total_collect_calls: 0,
            collect_cursors_seen: HashMap::new(),
            scripted_collects: HashMap::new(),
            stop_behavior: HashMap::new(),
            open_delay: Duration::ZERO,
            open_started: None,
            open_gate: None,
            collect_notify: Arc::new(Notify::new()),
            stop_notify: Arc::new(Notify::new()),
        }
    }
}

#[derive(Clone, Default)]
struct CountingFakePlugin {
    state: Arc<StdMutex<FakePluginState>>,
}

impl CountingFakePlugin {
    fn new() -> Self {
        Self::default()
    }

    fn plan_resolve(
        &self,
        connector_id: &str,
        event_name: &str,
        resolved: ResolvedSourceSubscription,
    ) {
        self.state.lock().unwrap().resolve_plans.insert(
            format!("{connector_id}::{event_name}"),
            FakeResolvePlan {
                outcome: Ok(resolved),
                delay: Duration::ZERO,
                gate: None,
                barrier: None,
            },
        );
    }

    fn plan_resolve_error(&self, connector_id: &str, event_name: &str, error: SourceHostError) {
        self.state.lock().unwrap().resolve_plans.insert(
            format!("{connector_id}::{event_name}"),
            FakeResolvePlan {
                outcome: Err(error),
                delay: Duration::ZERO,
                gate: None,
                barrier: None,
            },
        );
    }

    fn plan_resolve_gated(
        &self,
        connector_id: &str,
        event_name: &str,
        resolved: ResolvedSourceSubscription,
        gate: Arc<Notify>,
    ) {
        self.state.lock().unwrap().resolve_plans.insert(
            format!("{connector_id}::{event_name}"),
            FakeResolvePlan {
                outcome: Ok(resolved),
                delay: Duration::ZERO,
                gate: Some(gate),
                barrier: None,
            },
        );
    }

    fn plan_resolve_barrier(
        &self,
        connector_id: &str,
        event_name: &str,
        resolved: ResolvedSourceSubscription,
        barrier: Arc<Barrier>,
    ) {
        self.state.lock().unwrap().resolve_plans.insert(
            format!("{connector_id}::{event_name}"),
            FakeResolvePlan {
                outcome: Ok(resolved),
                delay: Duration::ZERO,
                gate: None,
                barrier: Some(barrier),
            },
        );
    }

    fn push_collect(&self, stream_id: &str, action: CollectAction) {
        self.state
            .lock()
            .unwrap()
            .scripted_collects
            .entry(stream_id.to_owned())
            .or_default()
            .push_back(action);
    }

    fn set_stop_behavior(&self, host_key: &ExclusiveHostKey, behavior: FakeStopBehavior) {
        self.state
            .lock()
            .unwrap()
            .stop_behavior
            .insert(host_key.clone(), behavior);
    }

    fn set_open_gate(&self, started: Arc<Notify>, gate: Arc<Notify>) {
        let mut guard = self.state.lock().unwrap();
        guard.open_started = Some(started);
        guard.open_gate = Some(gate);
    }

    fn clear_open_gate(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.open_started = None;
        guard.open_gate = None;
    }

    fn set_open_delay(&self, delay: Duration) {
        self.state.lock().unwrap().open_delay = delay;
    }

    fn active_consumers(&self, host_key: &ExclusiveHostKey) -> usize {
        self.state
            .lock()
            .unwrap()
            .active_consumers
            .get(host_key)
            .copied()
            .unwrap_or(0)
    }

    fn total_active_consumers(&self) -> usize {
        self.state.lock().unwrap().active_consumers.values().sum()
    }

    fn max_concurrent_consumers(&self, host_key: &ExclusiveHostKey) -> usize {
        self.state
            .lock()
            .unwrap()
            .max_concurrent_consumers
            .get(host_key)
            .copied()
            .unwrap_or(0)
    }

    fn total_opened_consumers(&self, host_key: &ExclusiveHostKey) -> usize {
        self.state
            .lock()
            .unwrap()
            .total_opened_consumers
            .get(host_key)
            .copied()
            .unwrap_or(0)
    }

    fn total_opened_all(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .total_opened_consumers
            .values()
            .sum()
    }

    fn total_collect_calls(&self) -> usize {
        self.state.lock().unwrap().total_collect_calls
    }

    fn cursors_seen(&self, stream_id: &str) -> Vec<Option<String>> {
        self.state
            .lock()
            .unwrap()
            .collect_cursors_seen
            .get(stream_id)
            .cloned()
            .unwrap_or_default()
    }

    fn collect_notify(&self) -> Arc<Notify> {
        self.state.lock().unwrap().collect_notify.clone()
    }
}

struct CountingFakeConnection {
    host_key: ExclusiveHostKey,
    plugin: CountingFakePlugin,
    stopped: AtomicBool,
}

#[async_trait]
impl ExclusiveSourceConnection for CountingFakeConnection {
    async fn collect(
        &self,
        params: CollectEventsParams,
        cancel: CancellationToken,
    ) -> Result<CollectEventsResult, SourceCollectError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(SourceCollectError::Stopped);
        }
        if cancel.is_cancelled() {
            return Err(SourceCollectError::Cancelled);
        }
        let next = {
            let mut guard = self.plugin.state.lock().unwrap();
            guard.total_collect_calls += 1;
            guard
                .collect_cursors_seen
                .entry(params.stream_id.clone())
                .or_default()
                .push(params.cursor.clone());
            let notify = guard.collect_notify.clone();
            let action = guard
                .scripted_collects
                .get_mut(&params.stream_id)
                .and_then(VecDeque::pop_front);
            notify.notify_waiters();
            action
        };
        match next {
            Some(action) => action,
            None => {
                let cursor_val = params.cursor.as_deref();
                Ok(make_collect_result(
                    &params.stream_id,
                    None,
                    cursor_val,
                    false,
                    Some(25),
                ))
            }
        }
    }

    async fn stop(&self) -> Result<(), SourceStopError> {
        let behavior = self
            .plugin
            .state
            .lock()
            .unwrap()
            .stop_behavior
            .get(&self.host_key)
            .cloned()
            .unwrap_or(FakeStopBehavior::ImmediateOk);
        match behavior {
            FakeStopBehavior::ImmediateOk => {
                if !self.stopped.swap(true, Ordering::SeqCst) {
                    let mut guard = self.plugin.state.lock().unwrap();
                    let active = guard
                        .active_consumers
                        .entry(self.host_key.clone())
                        .or_insert(0);
                    *active = active.saturating_sub(1);
                    *guard
                        .total_stopped_consumers
                        .entry(self.host_key.clone())
                        .or_insert(0) += 1;
                    guard.stop_notify.notify_waiters();
                }
                Ok(())
            }
            FakeStopBehavior::FailError => Err(SourceStopError::new("injected stop failure")),
            FakeStopBehavior::HangUntil(gate) => {
                gate.notified().await;
                if !self.stopped.swap(true, Ordering::SeqCst) {
                    let mut guard = self.plugin.state.lock().unwrap();
                    let active = guard
                        .active_consumers
                        .entry(self.host_key.clone())
                        .or_insert(0);
                    *active = active.saturating_sub(1);
                    *guard
                        .total_stopped_consumers
                        .entry(self.host_key.clone())
                        .or_insert(0) += 1;
                    guard.stop_notify.notify_waiters();
                }
                Ok(())
            }
            FakeStopBehavior::HangThenErr(gate) => {
                gate.notified().await;
                Err(SourceStopError::new("delayed stop failure"))
            }
        }
    }
}

#[async_trait]
impl ExclusiveSourceConnector for CountingFakePlugin {
    async fn resolve(
        &self,
        request: &ResolveSubscriptionRequest,
    ) -> Result<ResolvedSourceSubscription, SourceHostError> {
        let plan = {
            let mut guard = self.state.lock().unwrap();
            guard.total_resolve_calls += 1;
            let key = format!("{}::{}", request.connector_id, request.event_name);
            guard.resolve_plans.get(&key).cloned()
        };
        let Some(plan) = plan else {
            return Err(SourceHostError::DescriptorNotFound {
                event_name: request.event_name.clone(),
            });
        };
        if !plan.delay.is_zero() {
            tokio::time::sleep(plan.delay).await;
        }
        if let Some(gate) = plan.gate {
            gate.notified().await;
        }
        if let Some(barrier) = plan.barrier {
            barrier.wait().await;
        }
        plan.outcome
    }

    async fn open_connection(
        &self,
        spec: &SourceHostConnectionSpec,
    ) -> Result<Arc<dyn ExclusiveSourceConnection>, SourceHostError> {
        let (delay, started, gate) = {
            let guard = self.state.lock().unwrap();
            (
                guard.open_delay,
                guard.open_started.clone(),
                guard.open_gate.clone(),
            )
        };
        if let Some(started) = started {
            started.notify_waiters();
        }
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some(gate) = gate {
            gate.notified().await;
        }
        {
            let mut guard = self.state.lock().unwrap();
            let active = guard
                .active_consumers
                .entry(spec.exclusive_host_key.clone())
                .or_insert(0);
            *active += 1;
            let cur = *active;
            let max = guard
                .max_concurrent_consumers
                .entry(spec.exclusive_host_key.clone())
                .or_insert(0);
            if cur > *max {
                *max = cur;
            }
            *guard
                .total_opened_consumers
                .entry(spec.exclusive_host_key.clone())
                .or_insert(0) += 1;
        }
        Ok(Arc::new(CountingFakeConnection {
            host_key: spec.exclusive_host_key.clone(),
            plugin: self.clone(),
            stopped: AtomicBool::new(false),
        }))
    }
}

struct SelectiveAuthorizer {
    denied_agents: StdMutex<HashSet<String>>,
}

impl SelectiveAuthorizer {
    fn new(denied: &[&str]) -> Self {
        Self {
            denied_agents: StdMutex::new(denied.iter().map(|s| (*s).to_owned()).collect()),
        }
    }
}

#[async_trait]
impl SubscriptionAuthorizer for SelectiveAuthorizer {
    async fn check_authorization(
        &self,
        _binding_id: &str,
        owner_agent_id: &str,
        connector_id: &str,
        event_name: &str,
        delivery_mode: &str,
    ) -> AuthorizationDecision {
        if self.denied_agents.lock().unwrap().contains(owner_agent_id) {
            AuthorizationDecision::Denied {
                reason: "agent lacks grant for connector/event",
            }
        } else {
            AuthorizationDecision::Authorized {
                grant_digest: format!(
                    "{owner_agent_id}:{connector_id}:{event_name}:{delivery_mode}"
                ),
            }
        }
    }
}

fn attach_req(
    binding_id: &str,
    owner: &str,
    connector_id: &str,
    provider: &str,
    event_name: &str,
    compat: &str,
) -> AttachSubscriptionRequest {
    AttachSubscriptionRequest {
        binding_id: binding_id.to_owned(),
        binding_generation: 1,
        owner_agent_id: owner.to_owned(),
        connector_id: connector_id.to_owned(),
        trusted_provider_id: provider.to_owned(),
        event_name: event_name.to_owned(),
        delivery_mode: "poll".to_owned(),
        arguments: Map::new(),
        installation_scope: Map::new(),
        installation_compatibility: compat.to_owned(),
        known_exclusive_source: true,
        min_poll_interval_ms: 15,
    }
}

async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition did not become true within {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ============================================================================
// 1. Offline Contract Fixtures (declarations.json & identity-and-leases.json)
// ============================================================================

#[test]
fn contract_fixtures_declarations_and_identity_leases_match_exactly() {
    let declarations = fixture_json("declarations.json");
    for case in declarations["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let known_exclusive = case["knownExclusiveSource"].as_bool().unwrap();
        let desc: EventDescriptor = serde_json::from_value(case["descriptor"].clone()).unwrap();
        let actual = classify_consumption_declaration(&desc, known_exclusive);
        match case["expectedOutcome"].as_str().unwrap() {
            "accept" => {
                let path = actual.unwrap_or_else(|e| panic!("case {id} expected accept, got {e}"));
                match case["expectedPath"].as_str().unwrap() {
                    "exclusive_single_consumer" => {
                        let expected_recovery = match case["expectedRecovery"].as_str().unwrap() {
                            "offset" => EventRecoveryMode::Offset,
                            "live_only" => EventRecoveryMode::LiveOnly,
                            other => panic!("unexpected recovery {other}"),
                        };
                        assert_eq!(
                            path,
                            ConsumptionPath::ExclusiveSingleConsumer {
                                recovery: expected_recovery
                            },
                            "case {id}"
                        );
                    }
                    "replayable_existing_path" => {
                        assert_eq!(path, ConsumptionPath::ReplayableExistingPath, "case {id}");
                    }
                    other => panic!("unexpected expectedPath {other}"),
                }
            }
            "reject" => {
                let err = actual.unwrap_err();
                assert_eq!(
                    err.diagnostic_code(),
                    case["expectedError"].as_str().unwrap(),
                    "case {id}"
                );
            }
            other => panic!("unexpected expectedOutcome {other}"),
        }
    }

    let leases = fixture_json("identity-and-leases.json");
    for case in leases["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let left = &case["left"];
        let left_provider = left["trustedProviderId"].as_str().unwrap();

        if let Some(req_val) = left.get("resolveRequest") {
            let mut params = ResolveEventParams::new(req_val["name"].as_str().unwrap());
            params.arguments = req_val["arguments"].as_object().unwrap().clone();
            params.installation_scope = req_val
                .get("installationScope")
                .and_then(Value::as_object)
                .cloned();
            // Extra host-private top-level keys on resolveRequest fail validation before transport.
            let has_extra_top_key = req_val.as_object().unwrap().keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "schemaVersion" | "name" | "arguments" | "installationScope"
                )
            });
            if has_extra_top_key {
                assert_eq!(case["expectedOutcome"].as_str().unwrap(), "reject");
                assert_eq!(
                    case["expectedError"].as_str().unwrap(),
                    "invalid_resolve_request"
                );
                continue;
            }
            let req_check = validate_resolve_params(&params);
            if case["expectedOutcome"].as_str().unwrap() == "reject"
                && case["expectedError"].as_str().unwrap() == "invalid_resolve_request"
            {
                assert_eq!(
                    req_check.unwrap_err().diagnostic_code(),
                    "invalid_resolve_request",
                    "case {id}"
                );
                continue;
            }
            req_check.unwrap_or_else(|e| panic!("case {id} resolveRequest failed: {e}"));
        }

        let left_resp: ResolveEventResult =
            serde_json::from_value(left["resolveResponse"].clone()).unwrap();
        let left_validated = validate_and_derive_source(left_provider, None, &left_resp);

        if case.get("right").is_none() {
            let err = left_validated.unwrap_err();
            assert_eq!(
                err.diagnostic_code(),
                case["expectedError"].as_str().unwrap(),
                "case {id}"
            );
            continue;
        }

        let left_src =
            left_validated.unwrap_or_else(|e| panic!("case {id} left should validate: {e}"));
        let right = &case["right"];
        let right_provider = right["trustedProviderId"].as_str().unwrap();
        let right_resp: ResolveEventResult =
            serde_json::from_value(right["resolveResponse"].clone()).unwrap();
        let right_src = validate_and_derive_source(right_provider, None, &right_resp)
            .unwrap_or_else(|e| panic!("case {id} right should validate: {e}"));

        match case["expectedExclusiveKeyRelation"].as_str().unwrap() {
            "same_host_same_stream" => {
                assert_eq!(left_src.exclusive_host_key, right_src.exclusive_host_key);
                assert_eq!(left_src.stream_key, right_src.stream_key);
                assert_eq!(
                    left_src.exclusive_host_key.as_str(),
                    case["expectedExclusiveHostKey"].as_str().unwrap()
                );
                assert_eq!(
                    left_src.stream_key.as_str(),
                    case["expectedStreamKey"].as_str().unwrap()
                );
            }
            "distinct_host" => {
                assert_ne!(left_src.exclusive_host_key, right_src.exclusive_host_key);
            }
            "same_host_conflict" => {
                assert_eq!(left_src.exclusive_host_key, right_src.exclusive_host_key);
                assert_eq!(left_src.stream_key, right_src.stream_key);
                assert_ne!(left_src.intake_scope_digest, right_src.intake_scope_digest);
            }
            other => panic!("unexpected relation {other}"),
        }
    }
}

// ============================================================================
// 2. Concurrent N Subscriptions: Same Source = 1 Consumer, Distinct = Independent
// ============================================================================

#[tokio::test]
async fn concurrent_n_subscriptions_same_source_at_most_one_consumer_distinct_independent() {
    let plugin = CountingFakePlugin::new();
    // Slight open delay ensures concurrent attach tasks truly contend on the serialized lock.
    plugin.set_open_delay(Duration::from_millis(15));

    let bot_a = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg_msg",
            json!({ "allowedUpdates": ["message"] }),
        ),
    };
    let bot_b = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700998877",
            "updates",
            "sha256:tg_msg",
            json!({ "allowedUpdates": ["message"] }),
        ),
    };
    let feishu_cn = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::LiveOnly),
        resolved: make_resolve_result(
            "live_only",
            "open.feishu.cn",
            "feishu_app",
            "cli_app_01",
            "live_events",
            "sha256:fs_live",
            json!({}),
        ),
    };
    let lark_global = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::LiveOnly),
        resolved: make_resolve_result(
            "live_only",
            "open.larksuite.com",
            "feishu_app",
            "cli_app_01",
            "live_events",
            "sha256:fs_live",
            json!({}),
        ),
    };

    // Multiple aliases for Bot A all resolve to the same verified bot ID.
    for alias in ["tg-ops", "tg-dev", "tg-canary"] {
        plugin.plan_resolve(alias, "telegram.bot.updates", bot_a.clone());
    }
    plugin.plan_resolve("tg-bot-b", "telegram.bot.updates", bot_b);
    // Cross-descriptor sharing on Feishu CN: both descriptors map to same app + live_events.
    plugin.plan_resolve("feishu-cn", "feishu.chat.messages", feishu_cn.clone());
    plugin.plan_resolve("feishu-cn-alias", "feishu.mentions", feishu_cn);
    // Distinct environment (Lark global) with same app ID must stay independent.
    plugin.plan_resolve("lark-global", "feishu.chat.messages", lark_global);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    let mut set = JoinSet::new();
    // 12 concurrent subscriptions across 3 aliases for Bot A.
    for idx in 0..12usize {
        let mgr = manager.clone();
        let alias = match idx % 3 {
            0 => "tg-ops",
            1 => "tg-dev",
            _ => "tg-canary",
        };
        set.spawn(async move {
            let mut req = attach_req(
                &format!("sub_a_{idx}"),
                &format!("agent_{}", idx % 4),
                alias,
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            );
            req.arguments
                .insert("chatId".into(), Value::String(format!("-100{idx}")));
            mgr.attach_subscription(req, CancellationToken::new()).await
        });
    }
    // 4 concurrent subscriptions for distinct Bot B.
    for idx in 0..4usize {
        let mgr = manager.clone();
        set.spawn(async move {
            let req = attach_req(
                &format!("sub_b_{idx}"),
                &format!("agent_b_{idx}"),
                "tg-bot-b",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            );
            mgr.attach_subscription(req, CancellationToken::new()).await
        });
    }
    // Cross-descriptor concurrent subscriptions for Feishu CN.
    {
        let mgr = manager.clone();
        set.spawn(async move {
            let req = attach_req(
                "sub_fs_msg",
                "agent_fs_1",
                "feishu-cn",
                "feishu-mcp",
                "feishu.chat.messages",
                "compat:fs-v1",
            );
            mgr.attach_subscription(req, CancellationToken::new()).await
        });
    }
    {
        let mgr = manager.clone();
        set.spawn(async move {
            let req = attach_req(
                "sub_fs_mentions",
                "agent_fs_2",
                "feishu-cn-alias",
                "feishu-mcp",
                "feishu.mentions",
                "compat:fs-v1",
            );
            mgr.attach_subscription(req, CancellationToken::new()).await
        });
    }
    // Distinct Lark global subscription.
    {
        let mgr = manager.clone();
        set.spawn(async move {
            let req = attach_req(
                "sub_lark",
                "agent_lark",
                "lark-global",
                "feishu-mcp",
                "feishu.chat.messages",
                "compat:fs-v1",
            );
            mgr.attach_subscription(req, CancellationToken::new()).await
        });
    }

    let mut outcomes = Vec::new();
    while let Some(res) = set.join_next().await {
        outcomes.push(res.unwrap().expect("all valid attaches succeed"));
    }
    assert_eq!(outcomes.len(), 19);

    let key_a = ExclusiveHostKey::from_verified(
        "telegram-mcp",
        "api.telegram.org",
        "telegram_bot",
        "7700112233",
    );
    let key_b = ExclusiveHostKey::from_verified(
        "telegram-mcp",
        "api.telegram.org",
        "telegram_bot",
        "7700998877",
    );
    let key_fs =
        ExclusiveHostKey::from_verified("feishu-mcp", "open.feishu.cn", "feishu_app", "cli_app_01");
    let key_lark = ExclusiveHostKey::from_verified(
        "feishu-mcp",
        "open.larksuite.com",
        "feishu_app",
        "cli_app_01",
    );

    for key in [&key_a, &key_b, &key_fs, &key_lark] {
        assert_eq!(
            plugin.max_concurrent_consumers(key),
            1,
            "source {key} must never exceed 1 concurrent consumer"
        );
        assert_eq!(
            plugin.total_opened_consumers(key),
            1,
            "source {key} must open exactly 1 consumer"
        );
        assert_eq!(plugin.active_consumers(key), 1);
    }
    assert_eq!(plugin.total_active_consumers(), 4);

    let snap = manager.diagnostics_snapshot().await;
    assert_eq!(snap.hosts.len(), 4);
    let host_a = snap
        .hosts
        .iter()
        .find(|h| h.exclusive_host_key == key_a)
        .unwrap();
    assert_eq!(host_a.streams[0].active_subscribers, 12);
    let host_fs = snap
        .hosts
        .iter()
        .find(|h| h.exclusive_host_key == key_fs)
        .unwrap();
    assert_eq!(host_fs.streams[0].active_subscribers, 2);

    manager.shutdown_all().await;
    assert_eq!(plugin.total_active_consumers(), 0);
}

// ============================================================================
// 3. Conflicts, Authorization Isolation, and Zero Consumption on Resolve Error
// ============================================================================

#[tokio::test]
async fn conflict_auth_and_resolve_failures_never_open_extra_or_unverified_consumers() {
    let plugin = CountingFakePlugin::new();
    let bot_msg_only = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:msg_only",
            json!({ "allowedUpdates": ["message"] }),
        ),
    };
    let bot_msg_callbacks = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:msg_and_callbacks",
            json!({ "allowedUpdates": ["callback_query", "message"] }),
        ),
    };
    let bot_bad_identity = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "bot7700112233:raw-secret-marker",
            "updates",
            "sha256:msg_only",
            json!({}),
        ),
    };
    let bot_bad_intake = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700888888",
            "updates",
            "sha256:bad_intake",
            json!({ "chatId": "-1001001" }),
        ),
    };

    plugin.plan_resolve("tg-ops", "telegram.bot.updates", bot_msg_only.clone());
    plugin.plan_resolve("tg-callbacks", "telegram.bot.updates", bot_msg_callbacks);
    plugin.plan_resolve("tg-bad-id", "telegram.bot.updates", bot_bad_identity);
    plugin.plan_resolve("tg-bad-intake", "telegram.bot.updates", bot_bad_intake);
    plugin.plan_resolve_error(
        "tg-missing-decl",
        "telegram.bot.updates",
        SourceHostError::MissingConsumptionDeclaration {
            event_name: "telegram.bot.updates".into(),
        },
    );
    plugin.plan_resolve_error(
        "tg-v2",
        "telegram.bot.updates",
        SourceHostError::UnsupportedContractVersion { version: 2 },
    );
    plugin.plan_resolve_error(
        "tg-id-down",
        "telegram.bot.updates",
        SourceHostError::IdentityUnavailable {
            code: "IDENTITY_UNAVAILABLE",
        },
    );

    let authorizer = Arc::new(SelectiveAuthorizer::new(&["unauthorized_agent"]));
    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager =
        ExclusiveSourceHostManager::new(Arc::new(plugin.clone()), store, authorizer, fast_config());

    // 1. All resolution / capability / identity failures MUST result in ZERO consumers and ZERO collects.
    for (binding, alias, expected_code) in [
        (
            "bad_decl",
            "tg-missing-decl",
            "missing_consumption_declaration",
        ),
        ("bad_ver", "tg-v2", "unsupported_contract_version"),
        ("bad_unavail", "tg-id-down", "identity_unavailable"),
        ("bad_id", "tg-bad-id", "invalid_verified_identity"),
        ("bad_intake", "tg-bad-intake", "invalid_intake_arguments"),
    ] {
        let err = manager
            .attach_subscription(
                attach_req(
                    binding,
                    "agent_ok",
                    alias,
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.diagnostic_code(), expected_code);
    }
    // Host-private field in resolve arguments rejected before calling plugin.
    {
        let mut bad_req = attach_req(
            "bad_resolve_arg",
            "agent_ok",
            "tg-ops",
            "telegram-mcp",
            "telegram.bot.updates",
            "compat:tg-v1",
        );
        bad_req
            .arguments
            .insert("ownerAgentId".into(), Value::String("agent_ok".into()));
        let err = manager
            .attach_subscription(bad_req, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err.diagnostic_code(), "invalid_resolve_request");
    }
    assert_eq!(plugin.total_opened_all(), 0);
    assert_eq!(plugin.total_collect_calls(), 0);

    // 2. Attach one valid subscription on Bot A.
    let ok = manager
        .attach_subscription(
            attach_req(
                "sub_valid",
                "agent_ok",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!ok.reused_host);
    assert_eq!(plugin.total_opened_consumers(&ok.exclusive_host_key), 1);

    // 3. Incompatible intake scope on same bot rejected with source_conflict (no 2nd consumer).
    let scope_conflict = manager
        .attach_subscription(
            attach_req(
                "sub_conflict_scope",
                "agent_ok_2",
                "tg-callbacks",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(scope_conflict.diagnostic_code(), "source_conflict");

    // 4. Incompatible installation compatibility tag on same bot rejected with source_conflict.
    let install_conflict = manager
        .attach_subscription(
            attach_req(
                "sub_conflict_install",
                "agent_ok_2",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:different-binary",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(install_conflict.diagnostic_code(), "source_conflict");

    // 5. Unauthorized agent cannot piggyback on active Source Host (no grant merging).
    let denied = manager
        .attach_subscription(
            attach_req(
                "sub_denied",
                "unauthorized_agent",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.diagnostic_code(), "authorization_denied");

    assert_eq!(plugin.total_opened_consumers(&ok.exclusive_host_key), 1);
    assert_eq!(plugin.active_consumers(&ok.exclusive_host_key), 1);

    let snap = manager.diagnostics_snapshot().await;
    assert!(snap
        .recent_binding_errors
        .iter()
        .any(|e| e.binding_id == "sub_conflict_scope" && e.error_code == "source_conflict"));
    assert!(snap
        .recent_binding_errors
        .iter()
        .any(|e| e.binding_id == "sub_denied" && e.error_code == "authorization_denied"));

    manager.shutdown_all().await;
}

// ============================================================================
// 4. Creator Removal, Owner Exit, Pause/Remove Release, and Multi-Stream Host
// ============================================================================

#[tokio::test]
async fn creator_removal_keeps_peers_running_and_last_pause_or_remove_releases_lease() {
    let plugin = CountingFakePlugin::new();
    let stream_updates = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg_msg",
            json!({}),
        ),
    };
    let stream_secondary = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "business_updates",
            "sha256:tg_biz",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-ops", "telegram.bot.updates", stream_updates.clone());
    plugin.plan_resolve("tg-dev", "telegram.bot.updates", stream_updates);
    plugin.plan_resolve("tg-ops", "telegram.business.updates", stream_secondary);

    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:1"),
            Some("cur_1"),
            false,
            Some(15),
        )),
    );
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:2"),
            Some("cur_2"),
            false,
            Some(15),
        )),
    );

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    // Sub 1 is the FIRST creator of the Source Host.
    let a1 = manager
        .attach_subscription(
            attach_req(
                "sub_creator",
                "agent_creator",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let host_key = a1.exclusive_host_key.clone();
    let updates_stream = a1.stream_key.clone();

    // Sub 2 & Sub 3 join the same stream; Sub 4 joins a second independent stream on the same host.
    let a2 = manager
        .attach_subscription(
            attach_req(
                "sub_peer_b",
                "agent_b",
                "tg-dev",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(a2.reused_host && a2.reused_stream);

    let a3 = manager
        .attach_subscription(
            attach_req(
                "sub_peer_c",
                "agent_c",
                "tg-dev",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(a3.reused_host && a3.reused_stream);

    let a4 = manager
        .attach_subscription(
            attach_req(
                "sub_second_stream",
                "agent_d",
                "tg-ops",
                "telegram-mcp",
                "telegram.business.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(a4.reused_host && !a4.reused_stream);
    assert_eq!(plugin.total_opened_consumers(&host_key), 1);

    // Wait for initial batch commit.
    wait_until(Duration::from_secs(2), || {
        store
            .stream_state(&updates_stream)
            .and_then(|s| s.committed_cursor)
            .as_deref()
            == Some("cur_2")
    })
    .await;

    // 1. Delete the FIRST creator: host and stream MUST stay active without restart!
    let d1 = manager.remove_subscription("sub_creator").await;
    assert!(d1.detached && !d1.stream_stopped && !d1.host_released);
    assert_eq!(plugin.active_consumers(&host_key), 1);
    assert_eq!(plugin.total_opened_consumers(&host_key), 1);

    // Verify remaining peers continue collecting batches after creator removal.
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:3"),
            Some("cur_3"),
            false,
            Some(15),
        )),
    );
    wait_until(Duration::from_secs(2), || {
        store
            .stream_state(&updates_stream)
            .and_then(|s| s.committed_cursor)
            .as_deref()
            == Some("cur_3")
    })
    .await;
    let last_commit = store.recorded_commits().last().cloned().unwrap();
    assert_eq!(
        last_commit.participant_binding_ids,
        vec!["sub_peer_b".to_owned(), "sub_peer_c".to_owned()]
    );

    // 2. Owner exit for agent_b detaches sub_peer_b; sub_peer_c continues.
    let agent_b_outcomes = manager.cancel_agent_subscriptions("agent_b").await;
    assert_eq!(agent_b_outcomes.len(), 1);
    assert!(!agent_b_outcomes[0].host_released);
    assert_eq!(plugin.active_consumers(&host_key), 1);

    // 3. Remove last subscriber on second stream -> stops second stream, host still alive for updates.
    let d4 = manager.remove_subscription("sub_second_stream").await;
    assert!(d4.detached && d4.stream_stopped && !d4.host_released);
    assert_eq!(plugin.active_consumers(&host_key), 1);

    // 4. Pause the VERY LAST active subscription -> stops stream AND releases Source Host lease!
    let d3 = manager.pause_subscription("sub_peer_c").await;
    assert!(d3.detached && d3.stream_stopped && d3.host_released && !d3.stop_unconfirmed);
    assert_eq!(plugin.active_consumers(&host_key), 0);
    assert!(manager.diagnostics_snapshot().await.hosts.is_empty());

    // 5. Resuming sub_peer_c re-acquires lease, bumps generation 1 -> 2, and resumes from cur_3.
    let resumed = manager
        .attach_subscription(
            attach_req(
                "sub_peer_c",
                "agent_c",
                "tg-dev",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!resumed.reused_host);
    assert_eq!(resumed.stream_generation, 2);
    assert_eq!(plugin.total_opened_consumers(&host_key), 2);
    assert_eq!(plugin.max_concurrent_consumers(&host_key), 1);

    // Verify deletion of last subscription also releases lease cleanly.
    let d_final = manager.remove_subscription("sub_peer_c").await;
    assert!(d_final.detached && d_final.stream_stopped && d_final.host_released);
    assert_eq!(plugin.active_consumers(&host_key), 0);
}

// ============================================================================
// 5. Cancellation Races (During Resolve & During Open Connection)
// ============================================================================

#[tokio::test]
async fn cancel_races_during_resolve_and_open_leave_zero_orphan_consumers() {
    let plugin = CountingFakePlugin::new();
    let resolve_gate = Arc::new(Notify::new());
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700555555",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve_gated(
        "tg-gated",
        "telegram.bot.updates",
        bot.clone(),
        resolve_gate.clone(),
    );
    plugin.plan_resolve("tg-open", "telegram.bot.updates", bot);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    // Race 1: Cancel while events/resolve is in flight -> zero open_connection.
    let cancel_resolve = CancellationToken::new();
    let mgr_r = manager.clone();
    let cancel_r_clone = cancel_resolve.clone();
    let task_r = tokio::spawn(async move {
        mgr_r
            .attach_subscription(
                attach_req(
                    "sub_cancel_resolve",
                    "agent_1",
                    "tg-gated",
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                cancel_r_clone,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    cancel_resolve.cancel();
    assert_eq!(
        task_r.await.unwrap().unwrap_err(),
        SourceHostError::Cancelled
    );
    assert_eq!(plugin.total_opened_all(), 0);

    // Race 2: Caller A enters open_connection, gets cancelled while Caller B waits for host lock.
    let open_started = Arc::new(Notify::new());
    let open_gate = Arc::new(Notify::new());
    plugin.set_open_gate(open_started.clone(), open_gate.clone());

    let cancel_a = CancellationToken::new();
    let mgr_a = manager.clone();
    let cancel_a_clone = cancel_a.clone();
    let task_a = tokio::spawn(async move {
        mgr_a
            .attach_subscription(
                attach_req(
                    "sub_open_a",
                    "agent_a",
                    "tg-open",
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                cancel_a_clone,
            )
            .await
    });
    open_started.notified().await;

    // Launch Caller B while Caller A holds the host lock inside open_connection.
    let mgr_b = manager.clone();
    let task_b = tokio::spawn(async move {
        mgr_b
            .attach_subscription(
                attach_req(
                    "sub_open_b",
                    "agent_b",
                    "tg-open",
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                CancellationToken::new(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;

    // Cancel A, clear the open gate for B, and release A's open_connection.
    cancel_a.cancel();
    plugin.clear_open_gate();
    open_gate.notify_waiters();

    assert_eq!(
        task_a.await.unwrap().unwrap_err(),
        SourceHostError::Cancelled
    );
    let outcome_b = task_b
        .await
        .unwrap()
        .expect("Caller B must succeed cleanly");
    assert!(!outcome_b.reused_host);
    assert_eq!(plugin.active_consumers(&outcome_b.exclusive_host_key), 1);
    assert_eq!(
        plugin.max_concurrent_consumers(&outcome_b.exclusive_host_key),
        1
    );

    manager.shutdown_all().await;
    assert_eq!(plugin.total_active_consumers(), 0);
}

// ============================================================================
// 6. Stop-Before-Replace, Unconfirmed Stop Refusal, and Late-Result Isolation
// ============================================================================

#[tokio::test]
async fn replace_confirms_stop_first_blocks_unconfirmed_and_isolates_late_results() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-ops", "telegram.bot.updates", bot.clone());
    plugin.plan_resolve("tg-dev", "telegram.bot.updates", bot);
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:100"),
            Some("cur_100"),
            false,
            Some(20),
        )),
    );

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    let attached = manager
        .attach_subscription(
            attach_req(
                "sub_1",
                "agent_a",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let host_key = attached.exclusive_host_key.clone();
    let stream_key = attached.stream_key.clone();

    wait_until(Duration::from_secs(2), || {
        store
            .stream_state(&stream_key)
            .and_then(|s| s.committed_cursor)
            .as_deref()
            == Some("cur_100")
    })
    .await;
    let gen1_state = store.stream_state(&stream_key).unwrap();
    assert_eq!(gen1_state.stream_generation, 1);

    // 1. Confirmed stop-before-replace: old connection stops before new opens, gen 1 -> 2.
    let gens = manager
        .replace_host(&host_key, Some("tg-dev".into()), None)
        .await
        .unwrap();
    assert_eq!(gens, vec![(stream_key.clone(), 2)]);
    assert_eq!(plugin.max_concurrent_consumers(&host_key), 1);
    assert_eq!(plugin.active_consumers(&host_key), 1);
    assert_eq!(plugin.total_opened_consumers(&host_key), 2);

    // 2. Late result from superseded generation 1 is fenced and isolated!
    let late_err = store
        .commit_batch(StreamBatchCommitRequest {
            stream_key: stream_key.clone(),
            stream_generation: gen1_state.stream_generation,
            lease_token: gen1_state.lease_token.clone(),
            request_cursor: Some("cur_100".into()),
            participants: Vec::new(),
            batch: make_collect_result("updates", Some("tg:late"), Some("cur_late"), false, None),
            cursor_transition: StreamCursorTransition::Set("cur_late".into()),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        late_err,
        super::StreamProgressError::StaleGeneration {
            expected: 2,
            supplied: 1
        }
    ));
    assert_eq!(store.rejected_stale_commits(), 1);
    assert_eq!(
        store
            .stream_state(&stream_key)
            .unwrap()
            .committed_cursor
            .as_deref(),
        Some("cur_100"),
        "late result must never overwrite committed cursor"
    );

    // 3. Unconfirmed stop MUST refuse replacement and MUST NOT open a concurrent consumer.
    let release_stuck_stop = Arc::new(Notify::new());
    plugin.set_stop_behavior(
        &host_key,
        FakeStopBehavior::HangUntil(release_stuck_stop.clone()),
    );
    let gen2_state = store.stream_state(&stream_key).unwrap();
    let err = manager
        .replace_host(&host_key, Some("tg-ops".into()), None)
        .await
        .unwrap_err();
    assert_eq!(err, SourceHostError::StopConfirmationFailed);
    assert_eq!(
        plugin.total_opened_consumers(&host_key),
        2,
        "must not open 3rd consumer when 2nd consumer stop is unconfirmed"
    );
    let snap = manager.diagnostics_snapshot().await;
    assert_eq!(snap.hosts[0].state, HostLifecycleState::StopUnconfirmed);

    // Even a new attach must be rejected while stop is unconfirmed.
    let blocked = manager
        .attach_subscription(
            attach_req(
                "sub_new",
                "agent_b",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(blocked, SourceHostError::StopConfirmationFailed);
    assert_eq!(plugin.total_opened_consumers(&host_key), 2);

    // And gen2 was fenced when stop failed, so any late batch from stuck gen2 is rejected!
    let stuck_late = store
        .commit_batch(StreamBatchCommitRequest {
            stream_key: stream_key.clone(),
            stream_generation: gen2_state.stream_generation,
            lease_token: gen2_state.lease_token,
            request_cursor: Some("cur_100".into()),
            participants: Vec::new(),
            batch: make_collect_result("updates", Some("tg:stuck"), Some("cur_stuck"), false, None),
            cursor_transition: StreamCursorTransition::Set("cur_stuck".into()),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        stuck_late,
        super::StreamProgressError::StaleGeneration { .. }
    ));

    // Once the stuck stop finally finishes, the slot recovers cleanly on next attach.
    release_stuck_stop.notify_waiters();
    wait_until(Duration::from_secs(2), || {
        plugin.active_consumers(&host_key) == 0
    })
    .await;
    plugin.set_stop_behavior(&host_key, FakeStopBehavior::ImmediateOk);
    let recovered = manager
        .attach_subscription(
            attach_req(
                "sub_after_stop",
                "agent_b",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!recovered.reused_host);
    assert_eq!(plugin.max_concurrent_consumers(&host_key), 1);

    manager.shutdown_all().await;
}

// ============================================================================
// 7. Connector Hot-Reload Handover Across Aliases
// ============================================================================

#[tokio::test]
async fn hot_reload_and_disable_connector_hands_over_to_surviving_alias_safely() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-ops", "telegram.bot.updates", bot.clone());
    plugin.plan_resolve("tg-dev", "telegram.bot.updates", bot);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    // Creator uses tg-ops (owns initial connection); peer uses tg-dev (same verified bot).
    let a1 = manager
        .attach_subscription(
            attach_req(
                "sub_ops",
                "agent_a",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let _a2 = manager
        .attach_subscription(
            attach_req(
                "sub_dev",
                "agent_b",
                "tg-dev",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Disable tg-ops: detaches sub_ops and hands over connection cleanly to tg-dev.
    let report = manager.reload_connector("tg-ops", false, Vec::new()).await;
    assert_eq!(report.detached_bindings, vec!["sub_ops".to_owned()]);
    assert_eq!(report.replaced_hosts, vec![a1.exclusive_host_key.clone()]);
    assert!(report.failed.is_empty());
    assert_eq!(plugin.max_concurrent_consumers(&a1.exclusive_host_key), 1);
    assert_eq!(plugin.active_consumers(&a1.exclusive_host_key), 1);
    let snap = manager.diagnostics_snapshot().await;
    assert_eq!(snap.hosts[0].connection_connector_id, "tg-dev");
    assert_eq!(snap.hosts[0].streams[0].stream_generation, 2);
    assert_eq!(snap.hosts[0].streams[0].active_subscribers, 1);

    // Hot-reload tg-dev with updated subscription -> stops old, opens new, bumps gen 2 -> 3.
    let mut updated_dev = attach_req(
        "sub_dev",
        "agent_b",
        "tg-dev",
        "telegram-mcp",
        "telegram.bot.updates",
        "compat:tg-v1",
    );
    updated_dev.binding_generation = 2;
    let reload2 = manager
        .reload_connector("tg-dev", true, vec![updated_dev])
        .await;
    assert!(reload2.failed.is_empty());
    assert_eq!(reload2.attached.len(), 1);
    assert_eq!(reload2.attached[0].1.stream_generation, 3);
    assert_eq!(plugin.max_concurrent_consumers(&a1.exclusive_host_key), 1);

    manager.shutdown_all().await;
}

// ============================================================================
// 8. Commit Failure Never Prematurely Confirms + Conflict Backoff + Recovery
// ============================================================================

#[tokio::test]
async fn commit_failure_backpressure_conflict_backoff_and_daemon_recovery() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-ops", "telegram.bot.updates", bot);

    // Script:
    // 1. Collect returns cur_1 -> progress store fails transiently (cursor MUST NOT advance!)
    // 2. Collect returns cur_1 -> progress store pauses with backpressure (cursor MUST NOT advance!)
    // 3. Collect returns cur_1 -> commit succeeds!
    // 4. Collect returns GET_UPDATES_CONFLICT (cursor MUST stay cur_1!)
    // 5. Collect returns "" (unchanged -> cursor MUST stay cur_1!)
    // 6. Collect returns cur_2 -> commit succeeds!
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:1"),
            Some("cur_1"),
            false,
            Some(10),
        )),
    );
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:1"),
            Some("cur_1"),
            false,
            Some(10),
        )),
    );
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:1"),
            Some("cur_1"),
            false,
            Some(10),
        )),
    );
    plugin.push_collect(
        "updates",
        Err(SourceCollectError::Conflict {
            retry_after_ms: Some(10),
            json_rpc_code: Some(-32000),
        }),
    );
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            None,
            Some(""),
            false,
            Some(10),
        )),
    );
    plugin.push_collect(
        "updates",
        Ok(make_collect_result(
            "updates",
            Some("tg:2"),
            Some("cur_2"),
            false,
            Some(10),
        )),
    );

    let store = Arc::new(InMemoryStreamProgressStore::new());
    store.fail_next_commits(1);
    store.backpressure_next_commits(1);

    let manager1 = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    let attached = manager1
        .attach_subscription(
            attach_req(
                "sub_a",
                "agent_a",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let stream_key = attached.stream_key.clone();

    wait_until(Duration::from_secs(3), || {
        store
            .stream_state(&stream_key)
            .and_then(|s| s.committed_cursor)
            .as_deref()
            == Some("cur_2")
    })
    .await;

    let cursors = plugin.cursors_seen("updates");
    assert!(
        cursors.len() >= 6,
        "expected at least 6 collects, got {cursors:?}"
    );
    // First 3 attempts MUST all pass cursor = None because commit #1 failed and commit #2 hit backpressure!
    assert_eq!(cursors[0], None);
    assert_eq!(cursors[1], None);
    assert_eq!(cursors[2], None);
    // Attempts 4 (conflict), 5 (empty string unchanged), and 6 MUST all pass cursor = Some("cur_1")!
    assert_eq!(cursors[3].as_deref(), Some("cur_1"));
    assert_eq!(cursors[4].as_deref(), Some("cur_1"));
    assert_eq!(cursors[5].as_deref(), Some("cur_1"));

    let diag1 = manager1.diagnostics_snapshot().await;
    let stream_diag = &diag1.hosts[0].streams[0];
    assert_eq!(stream_diag.commit_failures, 1);
    assert_eq!(stream_diag.backpressure_pauses, 1);
    assert_eq!(stream_diag.conflict_count, 1);
    assert!(stream_diag.committed_batches >= 3);

    // Simulate daemon shutdown & restart with a fresh ExclusiveSourceHostManager over the same store.
    manager1.shutdown_all().await;
    assert_eq!(plugin.total_active_consumers(), 0);

    let plugin2 = CountingFakePlugin::new();
    let bot2 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700112233",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin2.plan_resolve("tg-ops", "telegram.bot.updates", bot2);
    plugin2.plan_resolve_error(
        "tg-broken",
        "telegram.bot.updates",
        SourceHostError::MissingConsumptionDeclaration {
            event_name: "telegram.bot.updates".into(),
        },
    );

    let manager2 = ExclusiveSourceHostManager::new(
        Arc::new(plugin2.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );
    let recovery = manager2
        .recover_persisted_subscriptions(vec![
            attach_req(
                "sub_a",
                "agent_a",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            attach_req(
                "sub_b",
                "agent_b",
                "tg-ops",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            attach_req(
                "sub_broken",
                "agent_c",
                "tg-broken",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
        ])
        .await;
    assert_eq!(recovery.attached.len(), 2);
    assert_eq!(recovery.failed.len(), 1);
    assert_eq!(
        recovery.failed[0].1.diagnostic_code(),
        "missing_consumption_declaration"
    );
    assert_eq!(recovery.attached[0].1.stream_generation, 2);
    assert_eq!(plugin2.total_opened_all(), 1);

    let notify2 = plugin2.collect_notify();
    if plugin2.total_collect_calls() == 0 {
        tokio::time::timeout(Duration::from_secs(2), notify2.notified())
            .await
            .expect("recovered stream should collect");
    }
    let recovered_cursors = plugin2.cursors_seen("updates");
    assert_eq!(
        recovered_cursors[0].as_deref(),
        Some("cur_2"),
        "daemon recovery MUST resume from last durably committed cursor"
    );

    manager2.shutdown_all().await;
    assert_eq!(plugin2.total_active_consumers(), 0);
}

// ============================================================================
// 9. Real uxc-mcp Transport Adapter Round-Trip
// ============================================================================

struct StaticUrlProvider {
    url: String,
}

#[async_trait]
impl McpConnectOptionsProvider for StaticUrlProvider {
    async fn connect_options(
        &self,
        _connector_id: &str,
    ) -> Result<McpConnectOptions, SourceHostError> {
        Ok(McpConnectOptions::new(McpEndpoint::StreamableHttp {
            url: self.url.clone(),
            auth: McpHttpAuth::Anonymous,
        }))
    }
}

#[tokio::test]
async fn uxc_adapter_drives_exclusive_source_host_over_real_mcp_http_transport() {
    use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct ServerCounts {
        resolves: usize,
        collects: usize,
        cursors: Vec<Option<String>>,
    }

    async fn handle_rpc(
        State(counts): State<Arc<StdMutex<ServerCounts>>>,
        Json(rpc): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let id = rpc["id"].clone();
        let method = rpc["method"].as_str().unwrap_or("");
        let body = match method {
            "server/discover" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {
                        "extensions": { "io.modelcontextprotocol/events": {} }
                    },
                    "serverInfo": { "name": "fake-tg-v1", "version": "1.0.0" }
                }
            }),
            "events/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "events": [{
                        "name": "telegram.bot.updates",
                        "delivery": ["poll"],
                        "_meta": {
                            "io.holon.consumption": {
                                "schemaVersion": 1,
                                "mode": "exclusive_single_consumer",
                                "recovery": "offset"
                            }
                        }
                    }]
                }
            }),
            "events/resolve" => {
                counts.lock().unwrap().resolves += 1;
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "schemaVersion": 1,
                        "consumption": { "mode": "exclusive_single_consumer", "recovery": "offset" },
                        "verifiedUpstream": {
                            "environment": "api.telegram.org",
                            "principalKind": "telegram_bot",
                            "principalId": "7700112233"
                        },
                        "stream": {
                            "streamId": "updates",
                            "intakeScopeDigest": "sha256:tg_wire",
                            "intakeArguments": { "allowedUpdates": ["message"] }
                        },
                        "route": { "schemaVersion": 1, "mode": "match_all" }
                    }
                })
            }
            "events/collect" => {
                let cursor = rpc["params"]["cursor"].as_str().map(str::to_owned);
                let mut guard = counts.lock().unwrap();
                guard.collects += 1;
                guard.cursors.push(cursor.clone());
                let next_cursor = if cursor.is_none() {
                    "wire_cur_1"
                } else {
                    "wire_cur_2"
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "schemaVersion": 1,
                        "streamId": "updates",
                        "events": [{
                            "sourceEventId": format!("tg:{}", guard.collects),
                            "eventType": "message",
                            "eligibleDescriptors": ["telegram.bot.updates"],
                            "timestamp": "2026-12-16T08:10:00Z",
                            "routingKeys": { "chat_id": ["-1001001"] },
                            "payload": { "seq": guard.collects }
                        }],
                        "cursor": next_cursor,
                        "hasMore": false,
                        "nextPollMs": 15,
                        "gap": null
                    }
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "method not found" }
            }),
        };
        (StatusCode::OK, Json(body))
    }

    let counts = Arc::new(StdMutex::new(ServerCounts::default()));
    let app = Router::new()
        .route("/mcp", post(handle_rpc))
        .with_state(counts.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let connector = Arc::new(UxcExclusiveSourceConnector::new(Arc::new(
        StaticUrlProvider { url },
    )));
    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        connector,
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    // Attach two aliases pointing to the same HTTP MCP server / verified bot.
    let a1 = manager
        .attach_subscription(
            attach_req(
                "wire_sub_1",
                "agent_1",
                "tg-alias-1",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:wire-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let a2 = manager
        .attach_subscription(
            attach_req(
                "wire_sub_2",
                "agent_2",
                "tg-alias-2",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:wire-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!a1.reused_host);
    assert!(a2.reused_host && a2.reused_stream);

    wait_until(Duration::from_secs(3), || {
        store
            .stream_state(&a1.stream_key)
            .and_then(|s| s.committed_cursor)
            .as_deref()
            == Some("wire_cur_2")
    })
    .await;

    let observed = counts.lock().unwrap();
    assert_eq!(observed.resolves, 2);
    assert!(observed.collects >= 2);
    assert_eq!(observed.cursors[0], None);
    assert_eq!(observed.cursors[1].as_deref(), Some("wire_cur_1"));
    drop(observed);

    manager.shutdown_all().await;
    server.abort();
}

// Helper for concise test assertions.
impl ExclusiveHostKey {
    fn from_verified(provider: &str, env: &str, kind: &str, id: &str) -> Self {
        let resolved =
            make_resolve_result("offset", env, kind, id, "updates", "sha256:x", json!({}));
        validate_and_derive_source(provider, None, &resolved)
            .unwrap()
            .exclusive_host_key
    }
}

#[test]
fn encode_key_segment_percent_encodes_reserved_bytes_in_uppercase() {
    let encoded = super::encode_key_segment("a:b/c d~._-中");
    assert_eq!(encoded, "a%3Ab%2Fc%20d~._-%E4%B8%AD");
}

#[tokio::test]
async fn stop_error_refuses_replacement_and_inflight_cancelled_batch_is_discarded() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700777777",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-err", "telegram.bot.updates", bot);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    let attached = manager
        .attach_subscription(
            attach_req(
                "sub_err",
                "agent_a",
                "tg-err",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let host_key = attached.exclusive_host_key.clone();

    plugin.set_stop_behavior(&host_key, FakeStopBehavior::FailError);
    let err = manager
        .replace_host(&host_key, None, None)
        .await
        .unwrap_err();
    assert_eq!(err, SourceHostError::StopConfirmationFailed);
    assert_eq!(plugin.total_opened_consumers(&host_key), 1);

    let snap = manager.diagnostics_snapshot().await;
    assert_eq!(snap.hosts[0].state, HostLifecycleState::StopUnconfirmed);
    assert_eq!(
        store
            .stream_state(&attached.stream_key)
            .unwrap()
            .stream_generation,
        2,
        "failed stop must fence the previous stream generation in progress store"
    );

    manager.shutdown_all().await;
}

#[tokio::test]
async fn late_inflight_collect_result_after_cancel_is_isolated_without_commit() {
    // Custom connection whose collect() ignores cancel until explicitly released,
    // simulating a slow/late RPC returning after the host cancelled the stream.
    struct LateReturnConnection {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        stop_delay: Duration,
    }

    #[async_trait]
    impl ExclusiveSourceConnection for LateReturnConnection {
        async fn collect(
            &self,
            _params: CollectEventsParams,
            _cancel: CancellationToken,
        ) -> Result<CollectEventsResult, SourceCollectError> {
            self.entered.notify_waiters();
            self.release.notified().await;
            Ok(make_collect_result(
                "updates",
                Some("tg:late_inflight"),
                Some("cur_should_not_commit"),
                false,
                Some(10),
            ))
        }

        async fn stop(&self) -> Result<(), SourceStopError> {
            if !self.stop_delay.is_zero() {
                tokio::time::sleep(self.stop_delay).await;
            }
            Ok(())
        }
    }

    struct SingleConnConnector {
        conn: Arc<dyn ExclusiveSourceConnection>,
    }

    #[async_trait]
    impl ExclusiveSourceConnector for SingleConnConnector {
        async fn resolve(
            &self,
            _request: &ResolveSubscriptionRequest,
        ) -> Result<ResolvedSourceSubscription, SourceHostError> {
            Ok(ResolvedSourceSubscription {
                declared_recovery: Some(EventRecoveryMode::Offset),
                resolved: make_resolve_result(
                    "offset",
                    "api.telegram.org",
                    "telegram_bot",
                    "7700666666",
                    "updates",
                    "sha256:tg",
                    json!({}),
                ),
            })
        }

        async fn open_connection(
            &self,
            _spec: &SourceHostConnectionSpec,
        ) -> Result<Arc<dyn ExclusiveSourceConnection>, SourceHostError> {
            Ok(self.conn.clone())
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let conn = Arc::new(LateReturnConnection {
        entered: entered.clone(),
        release: release.clone(),
        stop_delay: Duration::ZERO,
    });
    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(SingleConnConnector { conn }),
        store.clone(),
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    let attached = manager
        .attach_subscription(
            attach_req(
                "sub_late",
                "agent_a",
                "tg-late",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    entered.notified().await;

    // Trigger removal (cancels stream loop), then release the in-flight collect.
    let mgr = manager.clone();
    let detach_task = tokio::spawn(async move { mgr.remove_subscription("sub_late").await });
    tokio::time::sleep(Duration::from_millis(15)).await;
    release.notify_waiters();

    let detach = detach_task.await.unwrap();
    assert!(detach.detached && detach.stream_stopped && detach.host_released);
    assert!(
        store.recorded_commits().is_empty(),
        "late result returned after cancellation must be discarded before commit"
    );
    assert_eq!(
        store
            .stream_state(&attached.stream_key)
            .unwrap()
            .committed_cursor,
        None
    );
}

#[tokio::test]
async fn reconcile_unconfirmed_stop_after_timeout_err_does_not_double_poll_panic() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700119900",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-timeout-err", "telegram.bot.updates", bot);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    );

    let attached = manager
        .attach_subscription(
            attach_req(
                "sub_te",
                "agent_a",
                "tg-timeout-err",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let host_key = attached.exclusive_host_key.clone();

    // Stop hangs past stop_confirm_timeout, then completes with Err.
    let release = Arc::new(Notify::new());
    plugin.set_stop_behavior(&host_key, FakeStopBehavior::HangThenErr(release.clone()));
    let replace_err = manager
        .replace_host(&host_key, None, None)
        .await
        .unwrap_err();
    assert_eq!(replace_err, SourceHostError::StopConfirmationFailed);

    // Let background stop task finish with Err(SourceStopError).
    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Repeated attach & replace calls MUST fail closed with StopConfirmationFailed
    // and MUST NOT panic on a second poll of the completed JoinHandle.
    for attempt in 0..3 {
        let err = manager
            .attach_subscription(
                attach_req(
                    &format!("sub_retry_{attempt}"),
                    "agent_b",
                    "tg-timeout-err",
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, SourceHostError::StopConfirmationFailed);
    }
    let err2 = manager
        .replace_host(&host_key, None, None)
        .await
        .unwrap_err();
    assert_eq!(err2, SourceHostError::StopConfirmationFailed);
    assert_eq!(plugin.total_opened_consumers(&host_key), 1);

    manager.shutdown_all().await;
}

#[tokio::test]
async fn concurrent_same_binding_cross_host_attach_serializes_and_preserves_monotonic_generation() {
    let plugin = CountingFakePlugin::new();
    let bot_h1 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700100001",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    let bot_h2 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700100002",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    let bot_h3 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700100003",
            "updates",
            "sha256:tg",
            json!({}),
        ),
    };
    let bot_h4_conflict = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700100004",
            "updates",
            "sha256:tg_scope_a",
            json!({}),
        ),
    };
    let bot_h4_incompatible = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700100004",
            "updates",
            "sha256:tg_scope_b",
            json!({}),
        ),
    };

    let barrier = Arc::new(Barrier::new(2));
    plugin.plan_resolve("tg-h1", "telegram.bot.updates", bot_h1);
    plugin.plan_resolve_barrier("tg-h2", "telegram.bot.updates", bot_h2, barrier.clone());
    plugin.plan_resolve_barrier("tg-h3", "telegram.bot.updates", bot_h3, barrier);
    plugin.plan_resolve("tg-h4-a", "telegram.bot.updates", bot_h4_conflict);
    plugin.plan_resolve("tg-h4-b", "telegram.bot.updates", bot_h4_incompatible);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    // Start binding_x at gen=1 on H1.
    let h1 = manager
        .attach_subscription(
            attach_req(
                "binding_x",
                "agent_a",
                "tg-h1",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(plugin.active_consumers(&h1.exclusive_host_key), 1);

    // Concurrently migrate binding_x with gen=2 -> H2 and gen=3 -> H3.
    let mgr2 = manager.clone();
    let task2 = tokio::spawn(async move {
        let mut req = attach_req(
            "binding_x",
            "agent_a",
            "tg-h2",
            "telegram-mcp",
            "telegram.bot.updates",
            "compat:tg-v1",
        );
        req.binding_generation = 2;
        mgr2.attach_subscription(req, CancellationToken::new())
            .await
    });
    let mgr3 = manager.clone();
    let task3 = tokio::spawn(async move {
        let mut req = attach_req(
            "binding_x",
            "agent_a",
            "tg-h3",
            "telegram-mcp",
            "telegram.bot.updates",
            "compat:tg-v1",
        );
        req.binding_generation = 3;
        mgr3.attach_subscription(req, CancellationToken::new())
            .await
    });

    let r2 = task2.await.unwrap();
    let r3 = task3.await.unwrap();
    // gen=3 MUST always succeed; gen=2 either succeeded before gen=3 moved it or failed stale.
    let out3 = r3.expect("higher generation gen=3 must succeed");
    match r2 {
        Ok(_) => {}
        Err(SourceHostError::StaleBindingGeneration {
            existing: 3,
            supplied: 2,
        }) => {}
        Err(other) => panic!("unexpected gen=2 error: {other:?}"),
    }

    // Invariant: binding_x is active on ONLY H3, and H1/H2 are both released!
    let snap = manager.diagnostics_snapshot().await;
    assert_eq!(snap.hosts.len(), 1);
    assert_eq!(snap.hosts[0].exclusive_host_key, out3.exclusive_host_key);
    assert_eq!(snap.hosts[0].streams[0].active_subscribers, 1);
    assert_eq!(plugin.total_active_consumers(), 1);

    // Also verify failed cross-host move (conflict on target host H4) preserves binding_x on H3.
    manager
        .attach_subscription(
            attach_req(
                "other_on_h4",
                "agent_other",
                "tg-h4-a",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut bad_move = attach_req(
        "binding_x",
        "agent_a",
        "tg-h4-b",
        "telegram-mcp",
        "telegram.bot.updates",
        "compat:tg-v1",
    );
    bad_move.binding_generation = 4;
    let move_err = manager
        .attach_subscription(bad_move, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(move_err.diagnostic_code(), "source_conflict");
    // binding_x MUST still be active on H3!
    let snap_after = manager.diagnostics_snapshot().await;
    let h3_snap = snap_after
        .hosts
        .iter()
        .find(|h| h.exclusive_host_key == out3.exclusive_host_key)
        .expect("H3 must remain active after rejected move");
    assert_eq!(h3_snap.streams[0].active_subscribers, 1);

    manager.shutdown_all().await;
    assert_eq!(plugin.total_active_consumers(), 0);
}

#[tokio::test]
async fn same_host_stream_migration_does_not_cause_missed_remove_or_agent_cancel() {
    let plugin = CountingFakePlugin::new();
    let stream_s1 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700200001",
            "stream_s1",
            "sha256:s1",
            json!({}),
        ),
    };
    let stream_s2 = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700200001",
            "stream_s2",
            "sha256:s2",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-s1", "telegram.bot.updates", stream_s1);
    plugin.plan_resolve("tg-s2", "telegram.business.updates", stream_s2);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    // Attach binding_m on Host H / stream_s1, then migrate it to Host H / stream_s2.
    let a1 = manager
        .attach_subscription(
            attach_req(
                "binding_m",
                "agent_m",
                "tg-s1",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut migrate = attach_req(
        "binding_m",
        "agent_m",
        "tg-s2",
        "telegram-mcp",
        "telegram.business.updates",
        "compat:tg-v1",
    );
    migrate.binding_generation = 2;
    let a2 = manager
        .attach_subscription(migrate, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(a1.exclusive_host_key, a2.exclusive_host_key);
    assert_ne!(a1.stream_key, a2.stream_key);

    // Verify old stream_s1 has zero residual subscribers and only stream_s2 remains active.
    let mid_snap = manager.diagnostics_snapshot().await;
    assert_eq!(mid_snap.hosts.len(), 1);
    assert_eq!(mid_snap.hosts[0].streams.len(), 1);
    assert_eq!(mid_snap.hosts[0].streams[0].stream_key, a2.stream_key);
    assert_eq!(mid_snap.hosts[0].streams[0].active_subscribers, 1);

    // remove_subscription must find binding_m on stream_s2 and release the host cleanly.
    let removed = manager.remove_subscription("binding_m").await;
    assert!(removed.detached && removed.stream_stopped && removed.host_released);
    assert_eq!(removed.stream_key.as_ref(), Some(&a2.stream_key));
    assert_eq!(plugin.total_active_consumers(), 0);

    // Repeat with barrier-synchronized concurrent migration (S1 -> S2) + cancel_agent_subscriptions.
    // Even if `cancel_agent_subscriptions` starts while `binding_m2` is still on S1 and
    // acquires the host lock after `attach` has migrated it to S2, it must resolve the
    // real stream under the host lock without silently missing the binding.
    let race_barrier = Arc::new(Barrier::new(2));
    plugin.plan_resolve_barrier(
        "tg-s2-race",
        "telegram.business.updates",
        ResolvedSourceSubscription {
            declared_recovery: Some(EventRecoveryMode::Offset),
            resolved: make_resolve_result(
                "offset",
                "api.telegram.org",
                "telegram_bot",
                "7700200001",
                "stream_s2",
                "sha256:s2",
                json!({}),
            ),
        },
        race_barrier.clone(),
    );
    manager
        .attach_subscription(
            attach_req(
                "binding_m2",
                "agent_m",
                "tg-s1",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mgr_mig = manager.clone();
    let mgr_cancel = manager.clone();
    let cancel_barrier = race_barrier.clone();
    let t_mig = tokio::spawn(async move {
        let mut req = attach_req(
            "binding_m2",
            "agent_m",
            "tg-s2-race",
            "telegram-mcp",
            "telegram.business.updates",
            "compat:tg-v1",
        );
        req.binding_generation = 2;
        mgr_mig
            .attach_subscription(req, CancellationToken::new())
            .await
    });
    let t_cancel = tokio::spawn(async move {
        cancel_barrier.wait().await;
        mgr_cancel.cancel_agent_subscriptions("agent_m").await
    });
    let mig_res = t_mig.await.unwrap().expect("migration succeeds");
    let cancel_outcomes = t_cancel.await.unwrap();

    // If cancel ran after migration, it MUST have detached binding_m2 from stream_s2 in one shot
    // (leaving 0 hosts). If cancel ran before migration, only stream_s2 (never stream_s1) may remain.
    let snap = manager.diagnostics_snapshot().await;
    if !cancel_outcomes.is_empty()
        && cancel_outcomes[0].stream_key.as_ref() == Some(&mig_res.stream_key)
    {
        assert!(snap.hosts.is_empty());
        assert_eq!(plugin.total_active_consumers(), 0);
    } else {
        assert_eq!(snap.hosts.len(), 1);
        assert_eq!(snap.hosts[0].streams.len(), 1);
        assert_eq!(snap.hosts[0].streams[0].stream_key, mig_res.stream_key);
        let cleaned = manager.cancel_agent_subscriptions("agent_m").await;
        assert_eq!(cleaned.len(), 1);
        assert!(cleaned[0].host_released);
        assert!(manager.diagnostics_snapshot().await.hosts.is_empty());
        assert_eq!(plugin.total_active_consumers(), 0);
    }
}

#[test]
fn hygiene_rejects_nested_intake_filters_and_hyphenated_credential_keys() {
    let nested_chat: Map<String, Value> =
        serde_json::from_value(json!({ "options": { "chat_id": "-1001" } })).unwrap();
    assert_eq!(
        super::validate_intake_arguments(&nested_chat)
            .unwrap_err()
            .diagnostic_code(),
        "invalid_intake_arguments"
    );

    let hyphen_api_key: Map<String, Value> =
        serde_json::from_value(json!({ "headers": { "X-Api-Key": "nope" } })).unwrap();
    assert_eq!(
        super::validate_intake_arguments(&hyphen_api_key)
            .unwrap_err()
            .diagnostic_code(),
        "invalid_intake_arguments"
    );

    let mut bad_resolve = ResolveEventParams::new("telegram.bot.updates");
    bad_resolve
        .arguments
        .insert("OWNER_AGENT_ID".into(), Value::String("agent_a".into()));
    assert_eq!(
        validate_resolve_params(&bad_resolve)
            .unwrap_err()
            .diagnostic_code(),
        "invalid_resolve_request"
    );
}

#[tokio::test]
async fn generation_fenced_detach_preserves_newer_generation_and_detaches_matching() {
    let plugin = CountingFakePlugin::new();
    let tg_sub = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700990001",
            "updates",
            "sha256:fence-test",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-fence", "telegram.bot.updates", tg_sub);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let manager = Arc::new(ExclusiveSourceHostManager::new(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        fast_config(),
    ));

    let mut req = attach_req(
        "binding_fenced",
        "agent_a",
        "tg-fence",
        "telegram-mcp",
        "telegram.bot.updates",
        "compat:tg-v1",
    );
    req.binding_generation = 2;
    manager
        .attach_subscription(req, CancellationToken::new())
        .await
        .unwrap();

    // Older Exact or AtMost fence (gen 1) must NOT detach gen 2.
    let stale_exact = manager
        .remove_subscription_if_generation("binding_fenced", 1)
        .await;
    assert!(!stale_exact.detached);
    let stale_at_most = manager
        .remove_subscription_if_generation_at_most("binding_fenced", 1)
        .await;
    assert!(!stale_at_most.detached);
    assert_eq!(plugin.total_active_consumers(), 1);

    // Matching AtMost fence (gen 2) detaches gen 2 cleanly and releases the host.
    let detached = manager
        .remove_subscription_if_generation_at_most("binding_fenced", 2)
        .await;
    assert!(detached.detached && detached.stream_stopped && detached.host_released);
    assert_eq!(plugin.total_active_consumers(), 0);
}

#[test]
fn registry_package_and_legacy_stdio_derive_identical_canonical_provider_and_exclusive_keys() {
    use super::{
        derive_exclusive_provider_id, derive_trusted_provider_id, is_known_exclusive_provider,
    };
    use holon_config::{
        ConnectorInstanceConfigFile, ConnectorPackageProtocol, ConnectorPackageSource,
        ConnectorTransportConfigFile,
    };
    use std::collections::BTreeMap;

    let make_package = |id: &str| ConnectorInstanceConfigFile {
        transport: ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id: id.to_owned(),
            version: "0.1.0".to_owned(),
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None,
            config: BTreeMap::new(),
            allow_launch: true,
        },
        enabled: true,
        description: None,
        credential_profile: None,
        env: BTreeMap::new(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };
    let make_stdio = |program: &str| ConnectorInstanceConfigFile {
        transport: ConnectorTransportConfigFile::Stdio {
            program: program.to_owned(),
            args: vec![],
        },
        enabled: true,
        description: None,
        credential_profile: None,
        env: BTreeMap::new(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: Vec::new(),
    };

    // Telegram: Registry Package and legacy stdio binary derive identical canonical identity & keys.
    let tg_pkg = make_package("agentinbox-telegram-mcp");
    let tg_stdio = make_stdio("/usr/local/bin/agentinbox-telegram-mcp");
    let tg_pkg_provider = derive_trusted_provider_id(&tg_pkg);
    let tg_stdio_provider = derive_trusted_provider_id(&tg_stdio);
    assert_eq!(tg_pkg_provider.as_deref(), Some("telegram-mcp"));
    assert_eq!(tg_pkg_provider, tg_stdio_provider);
    assert_eq!(
        derive_exclusive_provider_id(&tg_pkg).unwrap(),
        "telegram-mcp"
    );
    assert_eq!(
        derive_exclusive_provider_id(&tg_stdio).unwrap(),
        "telegram-mcp"
    );
    assert!(is_known_exclusive_provider(tg_pkg_provider.as_deref()));

    let tg_resolved = make_resolve_result(
        "offset",
        "api.telegram.org",
        "telegram_bot",
        "7700112233",
        "updates",
        "sha256:tg_msg",
        json!({ "allowedUpdates": ["message"] }),
    );
    let tg_pkg_src = validate_and_derive_source(
        tg_pkg_provider.as_deref().unwrap(),
        Some(EventRecoveryMode::Offset),
        &tg_resolved,
    )
    .unwrap();
    let tg_stdio_src = validate_and_derive_source(
        tg_stdio_provider.as_deref().unwrap(),
        Some(EventRecoveryMode::Offset),
        &tg_resolved,
    )
    .unwrap();
    assert_eq!(
        tg_pkg_src.exclusive_host_key,
        tg_stdio_src.exclusive_host_key
    );
    assert_eq!(
        tg_pkg_src.exclusive_host_key.as_str(),
        "host:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233"
    );
    assert_eq!(tg_pkg_src.stream_key, tg_stdio_src.stream_key);
    assert_eq!(
        tg_pkg_src.stream_key.as_str(),
        "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates"
    );

    // Feishu: Registry Package and legacy stdio binary derive identical canonical identity & keys.
    let fs_pkg = make_package("agentinbox-feishu-mcp");
    let fs_stdio = make_stdio("agentinbox-feishu-mcp");
    let fs_pkg_provider = derive_trusted_provider_id(&fs_pkg);
    let fs_stdio_provider = derive_trusted_provider_id(&fs_stdio);
    assert_eq!(fs_pkg_provider.as_deref(), Some("feishu-mcp"));
    assert_eq!(fs_pkg_provider, fs_stdio_provider);
    assert!(is_known_exclusive_provider(fs_pkg_provider.as_deref()));

    let fs_resolved = make_resolve_result(
        "live_only",
        "open.feishu.cn",
        "feishu_app",
        "cli_app_01",
        "live_events",
        "sha256:fs_live",
        json!({}),
    );
    let fs_pkg_src = validate_and_derive_source(
        fs_pkg_provider.as_deref().unwrap(),
        Some(EventRecoveryMode::LiveOnly),
        &fs_resolved,
    )
    .unwrap();
    let fs_stdio_src = validate_and_derive_source(
        fs_stdio_provider.as_deref().unwrap(),
        Some(EventRecoveryMode::LiveOnly),
        &fs_resolved,
    )
    .unwrap();
    assert_eq!(
        fs_pkg_src.exclusive_host_key,
        fs_stdio_src.exclusive_host_key
    );
    assert_eq!(
        fs_pkg_src.exclusive_host_key.as_str(),
        "host:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_app_01"
    );
    assert_eq!(fs_pkg_src.stream_key, fs_stdio_src.stream_key);
    assert_eq!(
        fs_pkg_src.stream_key.as_str(),
        "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_app_01:live_events"
    );

    // GitHub: canonicalized consistently and not treated as exclusive.
    let gh_pkg = make_package("agentinbox-github-mcp");
    let gh_stdio = make_stdio("agentinbox-github-mcp");
    assert_eq!(
        derive_trusted_provider_id(&gh_pkg).as_deref(),
        Some("github-mcp")
    );
    assert_eq!(
        derive_trusted_provider_id(&gh_pkg),
        derive_trusted_provider_id(&gh_stdio)
    );
    assert!(!is_known_exclusive_provider(
        derive_trusted_provider_id(&gh_pkg).as_deref()
    ));

    // Other custom packages keep their package ID unchanged.
    let custom_pkg = make_package("custom-mcp");
    assert_eq!(
        derive_trusted_provider_id(&custom_pkg).as_deref(),
        Some("custom-mcp")
    );
    assert!(!is_known_exclusive_provider(
        derive_trusted_provider_id(&custom_pkg).as_deref()
    ));
}

#[tokio::test]
async fn stop_host_confirmed_rejects_empty_slot_with_unconfirmed_coordinator_and_abort_recovers() {
    let plugin = CountingFakePlugin::new();
    let bot = ResolvedSourceSubscription {
        declared_recovery: Some(EventRecoveryMode::Offset),
        resolved: make_resolve_result(
            "offset",
            "api.telegram.org",
            "telegram_bot",
            "7700991122",
            "updates",
            "sha256:tg_abort",
            json!({}),
        ),
    };
    plugin.plan_resolve("tg-abort", "telegram.bot.updates", bot);

    let store = Arc::new(InMemoryStreamProgressStore::new());
    let coordinator = super::ExclusiveCollectorCoordinator::new();
    let manager = Arc::new(ExclusiveSourceHostManager::with_coordinator(
        Arc::new(plugin.clone()),
        store,
        Arc::new(AllowAllAuthorizer),
        coordinator.clone(),
        fast_config(),
    ));

    let host_key = ExclusiveHostKey::from_verified_parts(
        "telegram-mcp",
        "api.telegram.org",
        "telegram_bot",
        "7700991122",
    )
    .unwrap();

    // 1. When slot is Empty but coordinator holds StopUnconfirmed,
    //    stop_host_confirmed MUST fail closed with StopConfirmationFailed (not Ok(false)).
    let lease = coordinator.acquire_legacy_collect(&host_key).unwrap();
    let gen = lease.generation();
    lease.mark_stop_unconfirmed();
    assert_eq!(
        manager.stop_host_confirmed(&host_key).await.unwrap_err(),
        SourceHostError::StopConfirmationFailed
    );
    assert!(coordinator.confirm_unconfirmed_stop(&host_key, gen));

    // 2. Hard task abort during open_connection in attach_subscription:
    //    CancelOpenLeaseGuard marks StopUnconfirmed immediately, stops the
    //    newly opened connection once open_connection resolves, and reconciles
    //    back to Vacant so subsequent attach succeeds with 0 leaked consumers!
    let open_started = Arc::new(Notify::new());
    let open_gate = Arc::new(Notify::new());
    plugin.set_open_gate(open_started.clone(), open_gate.clone());

    let mgr_attach = manager.clone();
    let task_attach = tokio::spawn(async move {
        mgr_attach
            .attach_subscription(
                attach_req(
                    "sub_abort_open",
                    "agent_1",
                    "tg-abort",
                    "telegram-mcp",
                    "telegram.bot.updates",
                    "compat:tg-v1",
                ),
                CancellationToken::new(),
            )
            .await
    });
    open_started.notified().await;
    task_attach.abort();
    let _ = task_attach.await;

    // Immediately fail-closed while open_connection is still blocked.
    assert!(coordinator.is_stop_unconfirmed(&host_key));
    assert_eq!(
        manager.stop_host_confirmed(&host_key).await.unwrap_err(),
        SourceHostError::StopConfirmationFailed
    );

    // Unblock open_connection -> CancelOpenLeaseGuard background cleanup stops
    // the connection and reconciles StopUnconfirmed back to Vacant!
    plugin.clear_open_gate();
    open_gate.notify_waiters();
    for _ in 0..100 {
        if !coordinator.is_stop_unconfirmed(&host_key) && plugin.active_consumers(&host_key) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!coordinator.is_stop_unconfirmed(&host_key));
    assert_eq!(plugin.active_consumers(&host_key), 0);

    // 3. Subsequent attach + hard task abort during replace_host's open_connection
    //    also cleans up cleanly and recovers without permanent deadlock!
    let attached = manager
        .attach_subscription(
            attach_req(
                "sub_post_abort",
                "agent_1",
                "tg-abort",
                "telegram-mcp",
                "telegram.bot.updates",
                "compat:tg-v1",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(plugin.active_consumers(&host_key), 1);

    let replace_started = Arc::new(Notify::new());
    let replace_gate = Arc::new(Notify::new());
    plugin.set_open_gate(replace_started.clone(), replace_gate.clone());
    let mgr_replace = manager.clone();
    let hk_replace = attached.exclusive_host_key.clone();
    let task_replace =
        tokio::spawn(async move { mgr_replace.replace_host(&hk_replace, None, None).await });
    replace_started.notified().await;
    task_replace.abort();
    let _ = task_replace.await;

    assert!(coordinator.is_stop_unconfirmed(&host_key));
    plugin.clear_open_gate();
    replace_gate.notify_waiters();
    for _ in 0..100 {
        if !coordinator.is_stop_unconfirmed(&host_key) && plugin.active_consumers(&host_key) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!coordinator.is_stop_unconfirmed(&host_key));
    assert_eq!(plugin.active_consumers(&host_key), 0);

    manager.shutdown_all().await;
}
