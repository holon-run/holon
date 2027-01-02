pub(crate) use std::{
    path::{Component, PathBuf},
    sync::Arc,
};

pub(crate) use anyhow::{anyhow, Result};
pub(crate) use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Query, State},
    http::{
        header::{
            ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, COOKIE, ETAG, IF_NONE_MATCH,
            LOCATION, SET_COOKIE,
        },
        HeaderMap, HeaderName, HeaderValue, Method, Request as AxumRequest, StatusCode, Uri,
    },
    middleware::{from_fn_with_state, map_response, Next},
    response::{sse::Event, IntoResponse, Response as AxumResponse},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
pub(crate) use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
pub(crate) use chrono::Utc;
pub(crate) use schemars::JsonSchema;
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use serde_json::{json, Value};
pub(crate) use tokio::time::Duration;
pub(crate) use tracing::{debug, warn, Span};

pub(crate) use holon_server::credentials::{
    bearer_session_credential, cookie_session_credential, session_credential, SESSION_COOKIE_NAME,
};
pub(crate) use holon_server::error::{
    bad_request, forbidden, http_error, not_found, runtime_error_status, service_unavailable,
    HttpErrorCommitState, HttpErrorEnvelope, HttpJsonRejection, HttpServerErrorMetadata,
};
#[cfg(unix)]
pub use holon_server::serve_unix;
pub(crate) use holon_server::{
    etag_for_bytes, if_none_match_satisfied, not_modified_response, prevent_agent_read_caching,
};

pub(crate) use crate::{
    config::{
        credential_store_path, list_credential_profiles_at, load_credential_store_at,
        load_persisted_config_at, set_config_key, set_credential_profile_at, unset_config_key,
        ControlTransportKind, CredentialKind, CredentialProfileStatus, HolonConfigFile,
        ModelRouteRef, PersistedConfigTransaction,
    },
    daemon::{graceful_runtime_shutdown, RuntimeConfigSurface, RuntimeServiceHandle},
    diagnostics,
    host::{PublicAgentError, RuntimeHost},
    ingress::{InboundRequest, WakeDisposition, WakeHint},
    policy::{default_authority_for_origin, validate_message_kind_for_origin},
    runtime::{CurrentRunAbortError, CurrentRunAbortMode, CurrentRunAbortRequest},
    runtime_error::{describe_runtime_error, RuntimeErrorDomain},
    skills::registry::SkillsRegistry,
    storage::EventLogPageOrder,
    system::{ExecutionScopeKind, HostLocalBoundary},
    types::{
        AdmissionContext, AgentState, AuditEvent, AuthorityClass, MessageBody,
        MessageDeliverySurface, MessageKind, MessageOrigin, OperatorTransportBinding,
        OperatorTransportBindingStatus, OperatorTransportCapabilities,
        OperatorTransportDeliveryAuth, OperatorTransportDeliveryAuthKind, Priority, TaskStatus,
        TaskStatusSnapshot, TaskStopResult, TodoItem, TurnTerminalRecord, WorkItemPlanStatus,
        WorkItemRecord, WorkItemState,
    },
};
#[cfg(test)]
mod agent_model_tests;
#[cfg(test)]
mod agent_status_deprecation_tests;
mod agents;
mod apps;
mod auth;
#[cfg(test)]
mod authentication_tests;
mod avatar;
pub(crate) mod connector_packages;
pub(crate) mod connectors;
#[cfg(test)]
mod connectors_tests;
mod content_reports;
mod control;
mod conversation;
mod events;
pub(crate) mod inbox;
mod jobs;
pub(crate) mod mcp;
#[cfg(test)]
mod model_refresh_tests;
mod notifications;
mod queue_messages;
mod tailscale_serve;
// S0 contract skeleton: DTOs/fixtures/capability evaluator are exercised by
// unit tests now and wired into handlers by the S2/S4/S5 slices.
mod desktop;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod observer_sync;
mod projection_gate;
mod skills;
mod startup_queue_degraded;
mod state;
#[cfg(test)]
mod state_workspace_tests;
mod tasks;
mod templates;
mod types;
mod unread;
mod web;
mod workspace_control;
mod workspace_files;
mod workspace_reconciliation;
pub use crate::runtime_db::InboxNotificationList;
pub use desktop::{DesktopCapabilities, RevealFileRequest};
pub use startup_queue_degraded::startup_queue_degraded_router;
pub use tailscale_serve::TailscaleServeStatus;
pub use unread::MarkBriefReadRequest;

// Re-export shared helpers used across submodules.
pub use auth::{
    AuthMethodResponse, CurrentUserResponse, DeviceLoginCancelRequest, DeviceLoginCancelResponse,
    DeviceLoginDecision, DeviceLoginDecisionRequest, DeviceLoginDecisionResponse,
    DeviceLoginLookupRequest, DeviceLoginLookupResponse, DeviceLoginPollPendingResponse,
    DeviceLoginPollRequest, DeviceLoginStartRequest, DeviceLoginStartResponse,
    NativeSessionResponse, PairingIssueResponse, PairingRedeemRequest, SessionExchangeRequest,
    SessionResponse,
};
pub use content_reports::{CreateContentReportRequest, CreateContentReportResponse};
pub use conversation::{
    ConversationActivityResponse, ConversationLocateRequest, ConversationLocateResponse,
    ConversationReadQuery, ConversationShadowQuery, ConversationStreamMessage,
    ConversationSummaryResponse, CONVERSATION_SHADOW_DEFAULT_LIMIT,
};
pub(crate) use holon_server::web::accepts_html;
pub(crate) use observer_sync::{
    advertised_observer_sync_capabilities, ObserverSyncCapabilityVerification,
};
pub(crate) use projection_gate::{
    ProjectionFailure, ProjectionGate, ProjectionGateError, ProjectionKey,
};
pub(crate) use state::{control_admission_context, current_boundary_metadata};
pub(crate) use web::web_asset_response;
pub use workspace_files::{ResolveFileReferencesRequest, ResolveFileReferencesResponse};

pub use agents::*;
pub use control::*;
pub use events::{events, events_stream, global_events_stream, message, messages_batch_get};
pub use inbox::callback_wake_alias_ingress as callback_ingress_wake;
pub use jobs::{create_job, job_status, JobRegistry};
pub use skills::{
    add_skill_to_catalog, disable_skill, enable_skill, install_skill, list_skills,
    remove_skill_from_catalog, skills_catalog, uninstall_skill,
};
pub(crate) use state::validate_invocation_context;
pub use state::{
    agent_model, agent_state, brief, briefs, briefs_batch_get, briefs_default, enqueue,
    enqueue_default, state_default, status, status_default, transcript, transcript_batch_get,
    transcript_default, transcript_entry, worktree_summary, worktree_summary_default,
};
pub use tasks::{
    cancel_timer, complete_work_item, create_command_task, create_timer, create_work_item,
    pick_work_item, task_input, task_output, task_status, task_stop, tasks, timer, timers,
    tool_execution, tool_execution_artifact, update_work_item, work_item, work_items,
    ToolExecutionArtifactContent,
};
pub use types::*;
pub use web::web_or_not_found_handler;

pub(crate) const STATE_BOOTSTRAP_TASK_LIMIT: usize = 40;
pub(crate) const STATE_BOOTSTRAP_WORK_ITEM_LIMIT: usize =
    crate::runtime::resident_work::STATE_ACTIVE_WORK_ITEM_LIMIT;
pub(crate) const STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT: usize = 512;
pub(crate) const STATE_BOOTSTRAP_LAST_TURN_TEXT_LIMIT: usize = 2048;
#[cfg(test)]
pub(crate) const STATE_BOOTSTRAP_TRANSCRIPT_DATA_STRING_LIMIT: usize = 8192;
#[cfg(test)]
pub(crate) const STATE_BOOTSTRAP_JSON_ARRAY_LIMIT: usize = 64;
#[derive(Clone)]
pub struct AppState {
    pub host: RuntimeHost,
    pub require_control_token: bool,
    pairing_tickets: Arc<std::sync::Mutex<auth::PairingTickets>>,
    device_logins: Arc<std::sync::Mutex<auth::DeviceLoginStore>>,
    tailscale_serve_change: Arc<std::sync::Mutex<()>>,
    loopback_http_addr: Option<std::net::SocketAddr>,
    transport: ControlTransportKind,
    pub runtime_service: Option<RuntimeServiceHandle>,
    pub advertise_url: Option<String>,
    pub web_dist: Option<Arc<PathBuf>>,
    desktop_integration: bool,
    pub skills_registry: Arc<tokio::sync::RwLock<SkillsRegistry>>,
    pub jobs: JobRegistry,
    pub skill_library_write_jobs: Arc<tokio::sync::Semaphore>,
    pub template_remote_source_sync_jobs: Arc<tokio::sync::Semaphore>,
    pub(crate) roster_snapshot_limits: observer_sync::RosterSnapshotLimits,
    pub(crate) projection_snapshot_limits: observer_sync::ProjectionSnapshotLimits,
    pub(crate) conversation_read_limits: conversation::ConversationReadLimits,
    pub(crate) unread_db_jobs: Arc<tokio::sync::Semaphore>,
    pub(crate) app_asset_streams: Arc<tokio::sync::Semaphore>,
    pub(crate) projection_gate: Arc<ProjectionGate>,
    pub(crate) models_cache: Arc<agents::ModelsResponseCache>,
    pub(crate) avatar_resources: Arc<avatar::AvatarResources>,
    connector_catalog_gates: Arc<connectors::ConnectorCatalogGates>,
    connector_oauth_device_jobs: Arc<connector_packages::ConnectorOAuthDeviceJobs>,
}

pub struct ApiJson<T>(pub(crate) T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = HttpJsonRejection;

    async fn from_request(
        request: AxumRequest<Body>,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        holon_server::error::extract_json(request, state)
            .await
            .map(Self)
    }
}

pub(crate) const DEFAULT_EVENT_STREAM_WINDOW: usize = 128;
pub(crate) use holon_domain::runtime_event::EVENT_STREAM_HEARTBEAT_INTERVAL;
pub use holon_domain::MAX_EVENT_STREAM_WINDOW;

impl AppState {
    pub fn share_listener_state_from(mut self, other: &Self) -> Self {
        self.pairing_tickets = other.pairing_tickets.clone();
        self.device_logins = other.device_logins.clone();
        self.tailscale_serve_change = other.tailscale_serve_change.clone();
        self.loopback_http_addr = other.loopback_http_addr;
        self.projection_gate = other.projection_gate.clone();
        self.models_cache = other.models_cache.clone();
        self.connector_catalog_gates = other.connector_catalog_gates.clone();
        self.connector_oauth_device_jobs = other.connector_oauth_device_jobs.clone();
        self
    }

    /// Stop projection admission and join real workers before tearing down the host.
    pub async fn close_projection_reads(&self) {
        self.projection_gate.close_and_drain().await;
    }

    /// Record bound TCP listeners before publishing either control router.
    pub fn with_http_listener_addresses(
        mut self,
        primary: std::net::SocketAddr,
        additional_loopback: Option<std::net::SocketAddr>,
    ) -> Self {
        self.loopback_http_addr = if primary.ip().is_loopback() {
            Some(primary)
        } else if primary.ip().is_unspecified() {
            let ip = match primary {
                std::net::SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                std::net::SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            };
            Some(std::net::SocketAddr::new(ip, primary.port()))
        } else {
            additional_loopback.filter(|address| address.ip().is_loopback())
        };
        self
    }

    pub fn for_tcp(host: RuntimeHost) -> Self {
        Self::for_tcp_with_runtime_service(host, None)
    }

    pub fn for_tcp_with_runtime_service(
        host: RuntimeHost,
        runtime_service: Option<RuntimeServiceHandle>,
    ) -> Self {
        let require_control_token = host
            .config()
            .control_token_required(ControlTransportKind::Tcp);
        let skills_registry = host.skills_registry();
        let jobs = JobRegistry::default();
        let skill_library_write_jobs = Arc::new(tokio::sync::Semaphore::new(1));
        let template_remote_source_sync_jobs = Arc::new(tokio::sync::Semaphore::new(1));
        let projection_config = host.config().api_projection.clone();
        let projection_gate = Arc::new(ProjectionGate::new(
            projection_config.max_leaders(),
            Duration::from_millis(projection_config.cache_ttl_ms()),
        ));
        Self {
            host,
            require_control_token,
            pairing_tickets: Arc::new(std::sync::Mutex::new(auth::PairingTickets::default())),
            device_logins: Arc::new(std::sync::Mutex::new(auth::DeviceLoginStore::default())),
            tailscale_serve_change: Arc::new(std::sync::Mutex::new(())),
            loopback_http_addr: None,
            transport: ControlTransportKind::Tcp,
            avatar_resources: Arc::new(avatar::AvatarResources::default()),
            runtime_service,
            advertise_url: None,
            web_dist: None,
            desktop_integration: false,
            skills_registry,
            jobs,
            skill_library_write_jobs,
            template_remote_source_sync_jobs,
            roster_snapshot_limits: observer_sync::RosterSnapshotLimits::default(),
            projection_snapshot_limits: observer_sync::ProjectionSnapshotLimits::default(),
            conversation_read_limits: conversation::ConversationReadLimits::default(),
            unread_db_jobs: Arc::new(tokio::sync::Semaphore::new(4)),
            app_asset_streams: Arc::new(tokio::sync::Semaphore::new(16)),
            projection_gate,
            models_cache: Arc::new(agents::ModelsResponseCache::new()),
            connector_catalog_gates: Arc::default(),
            connector_oauth_device_jobs: Arc::default(),
        }
    }

    pub fn for_unix(host: RuntimeHost) -> Self {
        Self::for_unix_with_runtime_service(host, None)
    }

    pub fn for_unix_with_runtime_service(
        host: RuntimeHost,
        runtime_service: Option<RuntimeServiceHandle>,
    ) -> Self {
        // Unix control is local IPC; filesystem permissions are the access boundary.
        let skills_registry = host.skills_registry();
        let jobs = JobRegistry::default();
        let skill_library_write_jobs = Arc::new(tokio::sync::Semaphore::new(1));
        let template_remote_source_sync_jobs = Arc::new(tokio::sync::Semaphore::new(1));
        let projection_config = host.config().api_projection.clone();
        let projection_gate = Arc::new(ProjectionGate::new(
            projection_config.max_leaders(),
            Duration::from_millis(projection_config.cache_ttl_ms()),
        ));
        Self {
            host,
            require_control_token: false,
            pairing_tickets: Arc::new(std::sync::Mutex::new(auth::PairingTickets::default())),
            device_logins: Arc::new(std::sync::Mutex::new(auth::DeviceLoginStore::default())),
            tailscale_serve_change: Arc::new(std::sync::Mutex::new(())),
            loopback_http_addr: None,
            transport: ControlTransportKind::Unix,
            avatar_resources: Arc::new(avatar::AvatarResources::default()),
            runtime_service,
            advertise_url: None,
            web_dist: None,
            desktop_integration: false,
            skills_registry,
            jobs,
            skill_library_write_jobs,
            template_remote_source_sync_jobs,
            roster_snapshot_limits: observer_sync::RosterSnapshotLimits::default(),
            projection_snapshot_limits: observer_sync::ProjectionSnapshotLimits::default(),
            conversation_read_limits: conversation::ConversationReadLimits::default(),
            unread_db_jobs: Arc::new(tokio::sync::Semaphore::new(4)),
            app_asset_streams: Arc::new(tokio::sync::Semaphore::new(16)),
            projection_gate,
            models_cache: Arc::new(agents::ModelsResponseCache::new()),
            connector_catalog_gates: Arc::default(),
            connector_oauth_device_jobs: Arc::default(),
        }
    }

    pub fn with_advertise_url(mut self, advertise_url: Option<String>) -> Self {
        self.advertise_url = advertise_url;
        self
    }

    fn uses_trusted_local_admission(&self) -> bool {
        self.transport == ControlTransportKind::Unix
    }

    pub fn with_desktop_integration(mut self, enabled: bool) -> Self {
        self.desktop_integration =
            enabled && cfg!(target_os = "macos") && self.transport == ControlTransportKind::Tcp;
        self
    }

    pub fn with_web_dist(mut self, web_dist: Option<PathBuf>) -> Self {
        self.web_dist = web_dist.map(Arc::new);
        self
    }
}

/// Listener-fronted probe router served while startup recovery is still in
/// flight (#4713).
///
/// The listen-first order binds and serves the daemon before startup
/// recovery and default-agent preparation finish, so this surface answers the
/// liveness probe (`/health`) immediately without touching the host: no
/// business route, no agent activation, no mutation. Unmatched routes answer
/// 503 rather than the router's default 404 so clients can distinguish a
/// starting daemon from a missing route. The full [`router`] replaces it
/// once recovery completes and the runtime is ready to dispatch.
pub fn startup_probe_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(control::health))
        // `daemon status` probes these paths over the unix socket (and the
        // authenticated TCP fallback). They must answer with the structured
        // Starting phase during recovery instead of a 404 that would report
        // the daemon as stopped (#4713). Neither handler touches host
        // mutations; both read only runtime-service and config state.
        .route(
            "/api/control/runtime/readiness",
            get(control::runtime_readiness),
        )
        .route("/api/control/runtime/status", get(control::startup_status))
        // Unmatched routes answer 503 instead of the router's default 404.
        // During the startup window a 404 reads as "no such route"/"no
        // daemon", which is how daemon detection misclassifies a starting
        // daemon; 503 keeps the answer retryable until the full router is
        // installed (#4713).
        .fallback(control::startup_route_unavailable)
        .with_state(Arc::new(state))
}

/// Shared swap point between the pre-recovery probe router and the full
/// daemon router (#4713).
///
/// The listen-first serve path binds one listener, serves [`startup_probe_router`]
/// through it while startup recovery runs, and installs the full [`router`]
/// here once the daemon is ready to dispatch. Requests captured during the
/// swap answer from the probe router; everything after answers from the full
/// router. No host mutation can happen through the probe router, which is what
/// keeps startup recovery's never-activated precondition intact.
#[derive(Clone)]
pub struct StartupRouterSwap {
    current: Arc<std::sync::RwLock<Option<Router>>>,
}

impl StartupRouterSwap {
    pub fn new() -> Self {
        Self {
            current: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Install the full daemon router, replacing the probe router.
    pub fn install(&self, router: Router) {
        *self
            .current
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(router);
    }

    fn load(&self) -> Option<Router> {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Default for StartupRouterSwap {
    fn default() -> Self {
        Self::new()
    }
}

/// Router served on the listen-first listener before and after the swap.
///
/// Before the swap it answers the `/health` liveness probe, the runtime
/// readiness and status probes, and a 503 fallback for every other route.
/// After [`StartupRouterSwap::install`] it delegates every request to the
/// full daemon router, so one bound listener serves the whole lifetime of
/// the daemon without rebinding.
pub fn startup_swap_router(probe_state: AppState, swap: StartupRouterSwap) -> Router {
    let probe = startup_probe_router(probe_state);
    let service = tower::service_fn(move |request: axum::extract::Request| {
        let swap = swap.clone();
        let probe = probe.clone();
        async move {
            use tower::ServiceExt as _;
            let full = swap.load();
            match full {
                Some(full) => full.oneshot(request).await,
                None => probe.oneshot(request).await,
            }
        }
    });
    // Both routers are fully stated; this wrapper only routes to whichever is
    // currently installed.
    Router::<()>::new().fallback_service(service)
}

pub fn router(state: AppState) -> Router {
    let config = state.host.config();
    let api_routes = Router::new()
        .route("/", get(agents::root))
        .route("/handshake", get(agents::handshake))
        .route("/agents/{agent_id}/avatar", get(avatar::get))
        .route("/models", get(agents::models_handler))
        .route("/models/refresh", post(agents::refresh_models_handler))
        .route("/models/providers", get(agents::model_providers_handler))
        .route(
            "/models/providers/{provider}/models",
            get(agents::provider_models_handler),
        )
        .route("/agents/list", get(agents::list_agent_entries))
        .route(
            "/agents/snapshot",
            get(observer_sync::agent_roster_snapshot),
        )
        .route(
            "/agents/{agent_id}/subagents",
            get(observer_sync::subagents),
        )
        .route(
            "/agents/{agent_id}/projection-snapshot",
            get(observer_sync::agent_projection_snapshot),
        )
        .route("/agents/brief-read-states", get(unread::brief_read_states))
        .route(
            "/agents/{agent_id}/brief-read-state",
            get(unread::brief_read_state),
        )
        .route(
            "/agents/{agent_id}/brief-read-cursor",
            post(unread::mark_brief_read),
        )
        .route(
            "/agents/{agent_id}/conversation",
            get(conversation::summary),
        )
        .route(
            "/agents/{agent_id}/conversation/locate",
            post(conversation::locate),
        )
        .route(
            "/content-reports",
            post(content_reports::create).layer(DefaultBodyLimit::max(
                content_reports::CONTENT_REPORT_BODY_LIMIT_BYTES,
            )),
        )
        .route(
            "/agents/{agent_id}/conversation/stream",
            get(conversation::stream),
        )
        .route(
            "/agents/{agent_id}/turns/{turn_id}/activities",
            get(conversation::activities),
        )
        .route(
            "/agents/{agent_id}/turns/{turn_id}/deletion-preview",
            get(conversation::turn_deletion_preview),
        )
        .route(
            "/agents/{agent_id}/turns/{turn_id}/content",
            delete(conversation::delete_turn_content),
        )
        .route(
            "/agents/{agent_id}/messages/{message_id}/withdraw",
            post(conversation::withdraw_message),
        )
        .route(
            "/agents/{agent_id}/queue/messages",
            get(queue_messages::list),
        )
        .route(
            "/agents/{agent_id}/queue/messages/{message_id}",
            get(queue_messages::inspect),
        )
        .route(
            "/agents/{agent_id}/queue/messages/{message_id}/promote",
            post(queue_messages::promote),
        )
        .route(
            "/agents/{agent_id}/queue/messages/{message_id}/inject",
            post(queue_messages::inject),
        )
        .route(
            "/agents/{agent_id}/queue/messages/{message_id}/discard",
            post(queue_messages::discard),
        )
        .route(
            "/control/agents/{agent_id}/conversation/shadow-diagnostics",
            get(conversation::shadow_diagnostics),
        )
        .route("/agents/{agent_id}/enqueue", post(state::enqueue))
        .route("/agents/{agent_id}", get(state::get_agent))
        .route("/agents/{agent_id}/status", get(state::status))
        .route("/agents/{agent_id}/model", get(state::agent_model))
        .route("/agents/{agent_id}/briefs", get(state::briefs))
        .route(
            "/agents/{agent_id}/briefs:batchGet",
            post(state::briefs_batch_get),
        )
        .route("/agents/{agent_id}/briefs/{brief_id}", get(state::brief))
        .route(
            "/agents/{agent_id}/state",
            get(state::agent_state).layer(map_response(prevent_agent_read_caching)),
        )
        .route("/events/stream", get(events::global_events_stream))
        .route("/notifications/pending", get(notifications::pending))
        .route("/notifications/recent", get(notifications::recent))
        .route("/jobs", post(jobs::create_job))
        .route("/jobs/{job_id}", get(jobs::job_status))
        .route(
            "/agents/{agent_id}/events",
            get(events::events).layer(map_response(prevent_agent_read_caching)),
        )
        .route(
            "/agents/{agent_id}/events/stream",
            get(events::events_stream),
        )
        .route(
            "/agents/{agent_id}/messages:batchGet",
            post(events::messages_batch_get),
        )
        .route(
            "/agents/{agent_id}/messages/{message_id}",
            get(events::message),
        )
        .route("/agents/{agent_id}/transcript", get(state::transcript))
        .route(
            "/agents/{agent_id}/transcript:batchGet",
            post(state::transcript_batch_get),
        )
        .route(
            "/agents/{agent_id}/transcript/{entry_id}",
            get(state::transcript_entry),
        )
        .route("/agents/{agent_id}/tasks", get(tasks::tasks))
        .route(
            "/agents/{agent_id}/tasks/{task_id}",
            get(tasks::task_status),
        )
        .route(
            "/agents/{agent_id}/tasks/{task_id}/output",
            get(tasks::task_output),
        )
        .route(
            "/agents/{agent_id}/tool-executions/{tool_execution_id}",
            get(tasks::tool_execution),
        )
        .route(
            "/agents/{agent_id}/tool-executions/{tool_execution_id}/artifacts/{artifact_index}",
            get(tasks::tool_execution_artifact),
        )
        .route(
            "/control/agents/{agent_id}/tasks/{task_id}/input",
            post(tasks::task_input),
        )
        .route(
            "/control/agents/{agent_id}/tasks/{task_id}/stop",
            post(tasks::task_stop),
        )
        .route("/agents/{agent_id}/work-items", get(tasks::work_items))
        .route(
            "/agents/{agent_id}/work-items/{work_item_id}",
            get(tasks::work_item),
        )
        .route(
            "/agents/{agent_id}/worktree-summary",
            get(state::worktree_summary),
        )
        .route("/agents/{agent_id}/timers", get(tasks::timers))
        .route("/agents/{agent_id}/timers/{timer_id}", get(tasks::timer))
        .route(
            "/control/agents/{agent_id}/tasks",
            post(tasks::create_command_task),
        )
        .route(
            "/control/agents/{agent_id}/work-items",
            post(tasks::create_work_item),
        )
        .route(
            "/control/agents/{agent_id}/work-items/{work_item_id}/pick",
            post(tasks::pick_work_item),
        )
        .route(
            "/control/agents/{agent_id}/work-items/{work_item_id}",
            patch(tasks::update_work_item),
        )
        .route(
            "/control/agents/{agent_id}/work-items/{work_item_id}/complete",
            post(tasks::complete_work_item),
        )
        .route(
            "/control/agents/{agent_id}/timers",
            post(tasks::create_timer),
        )
        .route(
            "/control/agents/{agent_id}/timers/{timer_id}",
            patch(tasks::edit_timer_content),
        )
        .route(
            "/control/agents/{agent_id}/timers/{timer_id}/cancel",
            post(tasks::cancel_timer),
        )
        .route(
            "/control/agents/{agent_id}/timers/{timer_id}/pause",
            post(tasks::pause_timer),
        )
        .route(
            "/control/agents/{agent_id}/timers/{timer_id}/resume",
            post(tasks::resume_timer),
        )
        .route(
            "/control/agents/{agent_id}/create",
            post(control::create_agent),
        )
        .route("/control/agents/tree", get(control::agent_tree))
        .route(
            "/control/agents/{agent_id}/detail",
            get(control::agent_detail).layer(map_response(prevent_agent_read_caching)),
        )
        .route(
            "/control/agents/{agent_id}/repair",
            post(control::repair_agent),
        )
        .route(
            "/control/agents/{agent_id}/quarantine/retry",
            post(control::retry_constructor_quarantine),
        )
        .route(
            "/control/agents/{agent_id}/queue/dispositions",
            get(control::queue_dispositions).layer(map_response(prevent_agent_read_caching)),
        )
        .route(
            "/control/agents/{agent_id}/queue/dead-letters/{message_id}/ack",
            post(control::acknowledge_queue_dead_letter),
        )
        .route(
            "/control/agents/{agent_id}/name",
            patch(control::rename_agent),
        )
        .route(
            "/control/agents/{agent_id}/promote",
            post(control::promote_agent),
        )
        .route("/control/agents/{agent_id}", delete(control::delete_agent))
        .route(
            "/control/agents/{agent_id}/cleanup-preflight",
            get(control::preflight_agent_cleanup).layer(map_response(prevent_agent_read_caching)),
        )
        .route(
            "/control/agent-deletions",
            get(control::list_agent_deletions),
        )
        .route(
            "/control/agent-deletions/resources",
            get(control::deletion_resources).post(control::retry_deletion_resource),
        )
        .route(
            "/control/agent-deletions/{deletion_id}",
            get(control::agent_deletion_record),
        )
        .route(
            "/control/agents/{agent_id}/delete-status",
            get(control::agent_deletion_status),
        )
        .route(
            "/control/agents/{agent_id}/deletion/migrate-policy-preflight",
            get(control::preflight_deletion_policy_migration)
                .layer(map_response(prevent_agent_read_caching)),
        )
        .route(
            "/control/agents/{agent_id}/deletion/resolve",
            post(control::resolve_agent_deletion),
        )
        .route(
            "/control/agents/{agent_id}/deletion/repair",
            get(control::inspect_agent_deletion_repair)
                .layer(map_response(prevent_agent_read_caching))
                .post(control::apply_agent_deletion_repair),
        )
        .route(
            "/control/agents/{agent_id}/reset-callback",
            post(control::reset_callback),
        )
        .route(
            "/control/agents/{agent_id}/inbox/status",
            get(inbox::status),
        )
        .route(
            "/control/agents/{agent_id}/inbox/entries",
            get(inbox::entries),
        )
        .route(
            "/control/agents/{agent_id}/inbox/entries/read",
            post(inbox::read_entries),
        )
        .route(
            "/control/agents/{agent_id}/inbox/entries/{entry_id}/read",
            post(inbox::read_entry),
        )
        .route(
            "/control/agents/{agent_id}/inbox/context",
            get(inbox::context),
        )
        .route(
            "/control/agents/{agent_id}/inbox/entries/{entry_id}",
            get(inbox::entry_detail),
        )
        .route(
            "/control/agents/{agent_id}/inbox/lookup",
            get(inbox::lookup),
        )
        .route("/control/agents/{agent_id}/inbox/ack", post(inbox::ack))
        .route(
            "/control/agents/{agent_id}/inbox/webhooks",
            get(inbox::webhooks_list),
        )
        .route(
            "/control/agents/{agent_id}/inbox/webhooks/ensure",
            post(inbox::webhooks_ensure),
        )
        .route(
            "/control/agents/{agent_id}/inbox/webhooks/rotate",
            post(inbox::webhooks_rotate),
        )
        .route(
            "/control/agents/{agent_id}/inbox/webhooks/revoke",
            post(inbox::webhooks_revoke),
        )
        .route(
            "/control/agents/{agent_id}/inbox/subscriptions",
            get(mcp::subscriptions_list).post(mcp::subscriptions_add),
        )
        .route(
            "/control/agents/{agent_id}/inbox/subscriptions/{binding_id}",
            get(mcp::subscriptions_status).delete(mcp::subscriptions_remove),
        )
        // Connector management (#5140): the agent-scoped read/call routes
        // moved from /mcp/ to /connectors/ in one step with no compatibility
        // alias.
        .route(
            "/control/agents/{agent_id}/connectors",
            get(mcp::installations_list),
        )
        .route(
            "/control/agents/{agent_id}/connectors/{connector_id}/tools",
            get(mcp::tools_list),
        )
        .route(
            "/control/agents/{agent_id}/connectors/{connector_id}/tools/call",
            post(mcp::tools_call),
        )
        // Per-agent connector bindings and sync triggers: generic control
        // admission; the declared caller is audit provenance only.
        .route(
            "/control/agents/{agent_id}/connectors/{connector_id}/binding",
            put(connectors::binding_upsert).delete(connectors::binding_remove),
        )
        .route(
            "/control/agents/{agent_id}/connectors/{connector_id}/sync",
            post(connectors::sync_agent),
        )
        // Shared connector definitions: reads use generic control
        // admission; writes require trusted management admission and a
        // fail-closed single-change audit.
        .route("/control/connectors", get(connectors::definitions_list))
        .route("/control/connectors", post(connectors::sync_shared))
        .route("/control/connectors/normalize", post(connectors::normalize))
        .route(
            "/control/connectors/{connector_id}",
            get(connectors::definition_show)
                .put(connectors::definition_put)
                .delete(connectors::definition_remove),
        )
        .route(
            "/control/connectors/{connector_id}/enabled",
            put(connectors::definition_set_enabled),
        )
        .route(
            "/control/connectors/{connector_id}/launch-approval",
            put(connectors::definition_set_launch_approval),
        )
        .route(
            "/control/connector-packages/catalog",
            get(connector_packages::catalog_index),
        )
        .route(
            "/control/connector-packages/catalog/{connector_id}/icon",
            get(connector_packages::catalog_icon),
        )
        .route(
            "/control/connector-packages/install",
            post(connector_packages::install),
        )
        .route(
            "/control/connector-packages/import",
            post(connector_packages::import_custom).layer(DefaultBodyLimit::max(
                connector_packages::IMPORT_BODY_LIMIT_BYTES,
            )),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/export",
            get(connector_packages::export),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code",
            get(connector_packages::oauth_auth_code_capabilities),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/start",
            post(connector_packages::oauth_auth_code_start),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/oauth/authorization-code/complete",
            post(connector_packages::oauth_auth_code_complete),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/oauth/device",
            get(connector_packages::oauth_device_capabilities),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}/oauth/device/start",
            post(connector_packages::oauth_device_start),
        )
        .route(
            "/control/connector-packages/oauth/device/{job_id}/cancel",
            post(connector_packages::oauth_device_cancel),
        )
        .route(
            "/control/connector-packages",
            get(connector_packages::installed_list),
        )
        .route(
            "/control/connector-packages/{source}/{id}/{version}",
            delete(connector_packages::uninstall),
        )
        .route(
            "/control/connectors/{connector_id}/upgrade",
            post(connector_packages::upgrade),
        )
        .route(
            "/control/connectors/{connector_id}/rollback",
            post(connector_packages::rollback),
        )
        .route(
            "/control/connectors/{connector_id}/sessions",
            get(mcp::connector_sessions_list),
        )
        .route(
            "/control/connectors/{connector_id}/sessions/kill",
            post(mcp::connector_session_kill),
        )
        .route(
            "/control/connectors/{connector_id}/sessions/restart",
            post(mcp::connector_sessions_restart),
        )
        .route(
            "/control/agents/{agent_id}/external-triggers",
            get(control::list_external_triggers),
        )
        .route(
            "/control/agents/{agent_id}/external-triggers/ensure",
            post(control::ensure_external_trigger),
        )
        .route(
            "/control/agents/{agent_id}/external-triggers/revoke",
            post(control::revoke_external_trigger),
        )
        .route(
            "/control/agents/{agent_id}/external-triggers/{external_trigger_id}/reveal",
            post(control::reveal_external_trigger),
        )
        .route("/control/workspaces", get(control::list_workspaces))
        .route(
            "/control/workspaces/repair",
            post(control::repair_workspace),
        )
        .route(
            "/control/agents/{agent_id}/workspace/attach",
            post(control::attach_workspace),
        )
        .route(
            "/control/agents/{agent_id}/workspace/exit",
            post(control::exit_workspace),
        )
        .route(
            "/control/agents/{agent_id}/workspace/detach",
            post(control::detach_workspace),
        )
        .route(
            "/control/agents/{agent_id}/workspace/state",
            get(workspace_control::workspace_state),
        )
        .route(
            "/control/agents/{agent_id}/workspace/switch",
            post(workspace_control::workspace_switch),
        )
        .route(
            "/control/agents/{agent_id}/worktrees",
            post(workspace_control::worktree_create),
        )
        .route(
            "/control/agents/{agent_id}/worktrees/remove",
            post(workspace_control::worktree_remove),
        )
        .route(
            "/control/workspaces/{workspace_id}/reconcile",
            post(workspace_reconciliation::reconcile),
        )
        .route(
            "/control/agents/{agent_id}/model",
            post(control::set_agent_model),
        )
        .route(
            "/control/agents/{agent_id}/model/clear",
            post(control::clear_agent_model),
        )
        .route(
            "/control/agents/{agent_id}/acp-model",
            post(control::set_agent_acp_model),
        )
        .route(
            "/control/agents/{agent_id}/acp-model/refresh",
            post(control::refresh_agent_acp_models),
        )
        .route(
            "/control/agents/{agent_id}/timezone",
            get(control::get_agent_timezone).post(control::set_agent_timezone),
        )
        .route(
            "/control/agents/{agent_id}/timezone/clear",
            post(control::clear_agent_timezone),
        )
        .route("/control/agents/{agent_id}/control", post(control::control))
        .route(
            "/control/agents/{agent_id}/current-run/abort",
            post(control::abort_current_run),
        )
        .route(
            "/control/agents/{agent_id}/acp-interactions",
            get(control::list_acp_interactions),
        )
        .route(
            "/control/agents/{agent_id}/acp-interactions/{interaction_id}",
            post(control::resolve_acp_interaction),
        )
        .route(
            "/control/agents/{agent_id}/prompt",
            post(control::control_prompt).layer(from_fn_with_state(
                Arc::new(state.clone()),
                control::prompt_body_limit,
            )),
        )
        .route("/control/remote-messages", post(control::remote_message))
        .route(
            "/control/remote-invocations/{id}",
            get(control::remote_invocation),
        )
        .route(
            "/control/agents/{agent_id}/send-message",
            post(control::control_send_agent_message),
        )
        .route(
            "/control/agents/{agent_id}/invoke",
            post(control::control_invoke_agent),
        )
        .route(
            "/control/agents/{agent_id}/enqueue",
            post(control::control_enqueue_agent),
        )
        .route(
            "/control/agents/{agent_id}/operator-bindings",
            post(control::create_operator_transport_binding),
        )
        .route(
            "/control/agents/{agent_id}/operator-ingress",
            post(control::operator_ingress),
        )
        .route(
            "/control/runtime/readiness",
            get(control::runtime_readiness),
        )
        .route("/control/runtime/status", get(control::runtime_status))
        .route(
            "/control/runtime/performance",
            get(control::runtime_performance),
        )
        .route("/control/runtime/metrics", get(control::runtime_metrics))
        .route("/control/runtime/traces", get(control::runtime_traces))
        .route(
            "/control/runtime/traces/search",
            get(control::runtime_trace_search),
        )
        .route(
            "/control/runtime/traces/{trace_id}",
            get(control::runtime_trace),
        )
        .route("/control/runtime/config", get(control::runtime_config))
        .route(
            "/control/network/tailscale/serve",
            get(tailscale_serve::status),
        )
        .route(
            "/control/network/tailscale/serve/enable",
            post(tailscale_serve::enable),
        )
        .route(
            "/control/network/tailscale/serve/disable",
            post(tailscale_serve::disable),
        )
        .route(
            "/control/runtime/config",
            patch(control::runtime_config_update),
        )
        .route(
            "/control/runtime/config/migrate-model-routes",
            post(control::runtime_config_migrate_model_routes),
        )
        .route(
            "/control/runtime/decision/local-onnx/preset/{preset}",
            get(control::runtime_decision_local_onnx_preset)
                .post(control::runtime_decision_local_onnx_preset_download),
        )
        .route(
            "/control/runtime/decision/local-onnx/preset/{preset}",
            delete(control::runtime_decision_local_onnx_preset_cancel),
        )
        .route(
            "/control/runtime/decision/test",
            post(control::runtime_decision_test),
        )
        .route("/control/runtime/shutdown", post(control::runtime_shutdown))
        .route(
            "/auth/codex/device/start",
            post(auth::start_codex_device_login),
        )
        .route(
            "/auth/{provider}/device/start",
            post(auth::start_oauth_device_login),
        )
        .route("/auth/oidc/start", get(auth::start_oidc_login))
        .route(
            "/auth/oidc/native/start",
            get(auth::start_native_oidc_login),
        )
        .route("/auth/oidc/callback", get(auth::complete_oidc_login))
        .route("/auth/method", get(auth::auth_method))
        .route("/auth/device/start", post(auth::start_device_login))
        .route("/auth/device/poll", post(auth::poll_device_login))
        .route("/auth/device/cancel", post(auth::cancel_device_login))
        .route("/auth/device/lookup", post(auth::lookup_device_login))
        .route("/auth/device/decision", post(auth::decide_device_login))
        .route("/auth/session/exchange", post(auth::exchange_session))
        .route("/auth/pairing/issue", post(auth::issue_pairing_ticket))
        .route("/auth/pairing/redeem", post(auth::redeem_pairing_ticket))
        .route(
            "/auth/pairing/redeem/native",
            post(auth::redeem_pairing_ticket_native),
        )
        .route(
            "/auth/session/exchange/native",
            post(auth::exchange_session_native),
        )
        .route("/auth/session/me", get(auth::session_me))
        .route("/auth/session/logout", post(auth::logout))
        .route(
            "/control/runtime/credentials",
            get(control::list_credentials),
        )
        .route(
            "/control/runtime/credentials/{profile}",
            put(control::set_credential),
        )
        .route(
            "/control/runtime/credentials/{profile}",
            delete(control::delete_credential),
        )
        .route(
            "/control/agents/{agent_id}/debug-prompt",
            post(control::control_debug_prompt),
        )
        .route(
            "/control/agents/{agent_id}/wake",
            post(control::control_wake),
        )
        .route(
            "/control/agents/{agent_id}/scheduler-repair",
            get(control::scheduler_repair_inspect).post(control::scheduler_repair_apply),
        )
        .route(
            "/callbacks/wake/{callback_token}",
            post(inbox::callback_wake_alias_ingress),
        )
        .route(
            "/inbox/webhooks/{webhook_token}",
            post(inbox::webhook_ingress),
        )
        .route("/enqueue", post(state::enqueue_default))
        .route("/agents/{agent_id}/skills", get(skills::list_skills))
        .route(
            "/agents/{agent_id}/skills/{skill_id}",
            get(skills::agent_skill_detail),
        )
        .route("/skills/catalog", get(skills::skills_catalog))
        .route("/skills/catalog/{skill_id}", get(skills::skill_detail))
        .route("/skills/catalog/add", post(skills::add_skill_to_catalog))
        .route(
            "/skills/catalog/remove",
            post(skills::remove_skill_from_catalog),
        )
        .route(
            "/skills/catalog/reconcile",
            post(skills::reconcile_skill_catalog),
        )
        .route(
            "/skills/catalog/refresh",
            post(skills::refresh_skill_catalog),
        )
        .route("/skills/catalog/update", post(skills::update_skill_catalog))
        .route("/skills/catalog/check", post(skills::check_skill_catalog))
        .route("/templates/catalog", get(templates::templates_catalog))
        .route(
            "/templates/catalog/{catalog_id}",
            get(templates::template_detail),
        )
        .route("/templates/catalog/check", post(templates::check_template))
        .route(
            "/templates/remote-sources/sync",
            post(templates::sync_template_remote_sources),
        )
        .route(
            "/control/templates/install",
            post(templates::install_template),
        )
        .route(
            "/control/templates/remove",
            post(templates::remove_template),
        )
        .route(
            "/control/agents/{agent_id}/skills/enable",
            post(skills::enable_skill),
        )
        .route(
            "/control/agents/{agent_id}/skills/disable",
            post(skills::disable_skill),
        )
        .route(
            "/control/agents/{agent_id}/skills/install",
            post(skills::install_skill),
        )
        .route(
            "/control/agents/{agent_id}/skills/uninstall",
            post(skills::uninstall_skill),
        )
        .route("/status", get(state::status_default))
        .route("/briefs", get(state::briefs_default))
        .route("/state", get(state::state_default))
        .route("/transcript", get(state::transcript_default))
        .route("/worktree-summary", get(state::worktree_summary_default));

    let api_routes = api_routes
        .route("/desktop/capabilities", get(desktop::capabilities))
        .route(
            "/desktop/reveal",
            post(desktop::reveal).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/file-references/resolve",
            post(workspace_files::resolve_file_references).layer(DefaultBodyLimit::max(
                workspace_files::FILE_REFERENCE_BODY_LIMIT_BYTES,
            )),
        )
        .route(
            "/workspaces/{workspace_id}/files",
            get(workspace_files::workspace_files_root),
        )
        .route(
            "/workspaces/{workspace_id}/files/{*path}",
            get(workspace_files::workspace_files),
        );
    let api_routes = api_routes
        .route("/search", post(agents::search))
        .route("/memory/get", post(agents::memory_get));
    let api_routes = api_routes.layer(from_fn_with_state(
        Arc::new(state.clone()),
        session_auth_middleware,
    ));
    let api_routes = api_routes.layer(from_fn_with_state(
        Arc::new(state.clone()),
        bootstrap_guard_middleware,
    ));
    let api_routes = api_routes.layer(from_fn_with_state(
        Arc::new(state.clone()),
        origin_guard_middleware,
    ));
    let app_routes = apps::router().layer(from_fn_with_state(
        Arc::new(state.clone()),
        session_auth_middleware,
    ));
    let app_routes = app_routes.layer(from_fn_with_state(
        Arc::new(state.clone()),
        bootstrap_guard_middleware,
    ));
    let app_routes = app_routes.layer(from_fn_with_state(
        Arc::new(state.clone()),
        origin_guard_middleware,
    ));

    holon_server::apply_http_layers(
        Router::new()
            .route("/health", get(control::health))
            .nest("/api", api_routes)
            .nest("/apps", app_routes)
            .fallback(web::web_or_not_found_handler),
        &config.api_cors,
    )
    .with_state(Arc::new(state))
}

async fn origin_guard_middleware(
    State(state): State<Arc<AppState>>,
    request: AxumRequest<Body>,
    next: Next,
) -> AxumResponse {
    match origin_guard_allows(&request, &state) {
        Ok(true) => return next.run(request).await,
        Ok(false) => {}
        Err(error) => return authentication_error_response(error).into_response(),
    }

    http_error(
        StatusCode::FORBIDDEN,
        HttpErrorEnvelope::new(
            "csrf_origin_rejected",
            "unsafe cookie-authenticated request has no permitted origin",
        ),
    )
    .into_response()
}

fn origin_guard_allows(
    request: &AxumRequest<Body>,
    state: &AppState,
) -> AuthenticationResult<bool> {
    if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        return Ok(true);
    }
    if state.uses_trusted_local_admission() {
        return Ok(true);
    }
    // Cookie Origin protection is opt-in so reverse-proxy deployments work
    // without requiring a deployment-specific public origin configuration.
    if state
        .host
        .config()
        .stored_config
        .api
        .csrf
        .trusted_origins
        .is_empty()
    {
        return Ok(true);
    }

    let path = request.uri().path();
    let api_path = path.strip_prefix("/api").unwrap_or(path);
    let requires_origin = matches!(api_path, "/auth/session/exchange" | "/auth/pairing/redeem");
    let has_cookie = cookie_session_credential(request.headers()).is_some();
    if !requires_origin {
        if !has_cookie {
            return Ok(true);
        }
        if bearer_request_is_authorized(request.headers(), state)? {
            return Ok(true);
        }
    }

    Ok(holon_server::origin::browser_origin_allowed(
        request.headers(),
        &state.host.config().stored_config.api.csrf.trusted_origins,
    ))
}

pub(crate) fn traced_json<T: Serialize>(
    route: &'static str,
    started_at: std::time::Instant,
    value: T,
) -> Result<AxumResponse, (StatusCode, Json<Value>)> {
    let bytes = serialize_json(route, &value)?;
    Ok(traced_json_bytes(route, started_at, bytes))
}

pub(crate) fn serialize_json<T: Serialize>(
    route: &'static str,
    value: &T,
) -> Result<Bytes, (StatusCode, Json<Value>)> {
    let serialization_started = std::time::Instant::now();
    let bytes = serde_json::to_vec(value).map_err(|err| error_response(err.into()))?;
    if route == "/agents/{agent_id}/state" {
        diagnostics::record_projection_state_serialization(serialization_started.elapsed());
    }
    Ok(Bytes::from(bytes))
}

pub(crate) fn traced_json_bytes(
    route: &'static str,
    started_at: std::time::Instant,
    bytes: Bytes,
) -> AxumResponse {
    let build_elapsed = started_at.elapsed();
    diagnostics::record_http_json_response(route, build_elapsed, bytes.len());
    holon_server::warn_if_slow_json_response(route, build_elapsed, bytes.len());
    ([(CONTENT_TYPE, "application/json")], bytes).into_response()
}

/// 200 JSON response for a stale-served projection: the bytes are the last
/// good projection, and the observer-sync contract requires transient old
/// data to be marked, so clients can distinguish it from a fresh build.
pub(crate) fn traced_json_bytes_with_stale_marker(
    route: &'static str,
    started_at: std::time::Instant,
    bytes: Bytes,
) -> AxumResponse {
    let build_elapsed = started_at.elapsed();
    diagnostics::record_http_json_response(route, build_elapsed, bytes.len());
    (
        [
            (CONTENT_TYPE, "application/json"),
            (
                axum::http::HeaderName::from_static("x-holon-projection-stale"),
                "true",
            ),
        ],
        bytes,
    )
        .into_response()
}

/// 200 JSON response carrying the ETag, with the standard tracing/diagnostics.
pub(crate) fn traced_json_bytes_with_etag(
    route: &'static str,
    started_at: std::time::Instant,
    bytes: Bytes,
    etag: String,
) -> AxumResponse {
    let build_elapsed = started_at.elapsed();
    diagnostics::record_http_json_response(route, build_elapsed, bytes.len());
    (
        [(CONTENT_TYPE, "application/json"), (ETAG, etag.as_str())],
        bytes,
    )
        .into_response()
}

/// 304 Not Modified carrying the still-valid ETag and no body.
pub(crate) fn projection_gate_error_response(
    route: &'static str,
    error: ProjectionGateError,
) -> AxumResponse {
    // Owned builds do not run in any waiter's request-local metadata scope.
    let diagnostic = (route == state::STATE_ROUTE).then(|| match &error {
        ProjectionGateError::Build(failure) => failure
            .state_diagnostic
            .unwrap_or(state::StateDiagnostic::GATE),
        _ => state::StateDiagnostic::GATE,
    });
    match error {
        ProjectionGateError::Build(failure) => {
            let code = failure.error_code().unwrap_or("unknown");
            if let Some(diagnostic) = diagnostic.filter(|_| failure.status().is_server_error()) {
                let mut metadata = HttpServerErrorMetadata::new(
                    diagnostic.stage,
                    diagnostic.domain,
                    code,
                    failure.retryable().unwrap_or(false),
                    HttpErrorCommitState::NotApplicable,
                );
                metadata.category = Some(diagnostic.category);
                holon_server::error::record_http_error_metadata(metadata);
            }
            warn!(
                route,
                status = failure.status().as_u16(),
                stage = diagnostic.map(|d| d.stage),
                category = diagnostic.map(|d| d.category),
                code,
                retryable = ?failure.retryable(),
                "projection request failed"
            );
            failure.into_http_error().into_response()
        }
        ProjectionGateError::Rejected => {
            warn!(
                route,
                stage = diagnostic.map(|d| d.stage),
                category = diagnostic.map(|d| d.category),
                status = StatusCode::TOO_MANY_REQUESTS.as_u16(),
                code = "projection_busy",
                retryable = true,
                "projection request failed"
            );
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "1")],
                Json(
                    HttpErrorEnvelope::new(
                        "projection_busy",
                        "projection capacity is busy; retry later",
                    )
                    .hint("keep the current projection and retry on the next scheduled refresh")
                    .retryable(true),
                ),
            )
                .into_response()
        }
        ProjectionGateError::StaleServed(_) => {
            // Defensive: stale-served payloads are handled by the caller with
            // the stale marker header. If one reaches here, surface a
            // retryable 503 instead of hiding the assembly failure behind
            // fresh-looking bytes.
            warn!(
                route,
                status = StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                code = "projection_stale_unhandled",
                retryable = true,
                "projection request failed"
            );
            http_error(
                StatusCode::SERVICE_UNAVAILABLE,
                HttpErrorEnvelope::new(
                    "projection_stale_unhandled",
                    "projection assembly failed and the stale fallback was not served",
                )
                .retryable(true),
            )
            .into_response()
        }
    }
}
#[derive(Debug)]
pub(crate) enum AuthenticationError {
    Rejected(&'static str),
    Infrastructure(anyhow::Error),
}

impl std::fmt::Display for AuthenticationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(reason) => f.write_str(reason),
            Self::Infrastructure(error) => std::fmt::Display::fmt(error, f),
        }
    }
}

pub(crate) type AuthenticationResult<T> = std::result::Result<T, AuthenticationError>;

pub(crate) fn authentication_error_response(
    error: AuthenticationError,
) -> (StatusCode, Json<Value>) {
    match error {
        AuthenticationError::Rejected(reason) => auth_required(reason),
        AuthenticationError::Infrastructure(source) => error_response(source),
    }
}

pub(crate) fn authorize_control(headers: &HeaderMap, state: &AppState) -> AuthenticationResult<()> {
    control_admission(headers, state).map(|_| ())
}

/// Record the actual admission path for recovery audit without re-authenticating
/// under a second, potentially different session or credential policy.
enum ControlAdmission {
    TrustedLocal,
    Local,
    Session(String),
    StaticToken,
}

fn control_admission(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<ControlAdmission> {
    if state.uses_trusted_local_admission() {
        return Ok(ControlAdmission::TrustedLocal);
    }
    if state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc {
        return authenticate_session(headers, state)
            .map(|session| ControlAdmission::Session(session.user_id));
    }
    let infrastructure_error = if session_credential(headers).is_some() {
        match authenticate_session(headers, state) {
            Ok(session) => return Ok(ControlAdmission::Session(session.user_id)),
            Err(AuthenticationError::Rejected(_)) => None,
            Err(error @ AuthenticationError::Infrastructure(_)) => Some(error),
        }
    } else {
        None
    };
    if !state.require_control_token {
        return Ok(ControlAdmission::Local);
    }
    let static_result = (|| {
        let config = state.host.config();
        let expected_token =
            config
                .control_token
                .as_deref()
                .ok_or(AuthenticationError::Rejected(
                    "control token required but not configured",
                ))?;
        let provided = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(AuthenticationError::Rejected(
                "missing Authorization header",
            ))?;
        let token = provided
            .strip_prefix("Bearer ")
            .ok_or(AuthenticationError::Rejected(
                "invalid Authorization scheme",
            ))?;
        if token != expected_token {
            return Err(AuthenticationError::Rejected("invalid control token"));
        }
        Ok(())
    })();
    match static_result {
        Ok(()) => Ok(ControlAdmission::StaticToken),
        Err(rejection) => Err(infrastructure_error.unwrap_or(rejection)),
    }
}

pub(crate) fn authorize_remote_access(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<()> {
    if state.uses_trusted_local_admission() {
        return Ok(());
    }
    if state.require_control_token
        || state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc
    {
        authorize_control(headers, state)?;
    }
    Ok(())
}

fn bearer_request_is_authorized(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<bool> {
    let Some(credential) = bearer_session_credential(headers) else {
        return Ok(false);
    };
    if state.host.config().control_token.as_deref() == Some(credential.as_str()) {
        return Ok(true);
    }
    match authenticate_session_credential(&credential, state) {
        Ok(_) => Ok(true),
        Err(AuthenticationError::Rejected(_)) => Ok(false),
        Err(error @ AuthenticationError::Infrastructure(_)) => Err(error),
    }
}

/// Authenticate a request by trying each presented session credential in
/// priority order: the `Authorization: Bearer` session first, then the
/// `holon_session` cookie. Browsers upgrading from a static-token deployment
/// may keep sending a stale Bearer token; it must not mask a valid session
/// cookie, or OIDC logins loop between the callback and the login page.
pub(crate) fn authenticate_session(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<crate::authentication::AuthSessionRecord> {
    authenticate_session_credentials(
        [
            bearer_session_credential(headers),
            cookie_session_credential(headers),
        ]
        .into_iter()
        .flatten(),
        |credential| authenticate_session_credential(credential, state),
    )
}

fn authenticate_session_credentials(
    credentials: impl IntoIterator<Item = String>,
    mut authenticate: impl FnMut(&str) -> AuthenticationResult<crate::authentication::AuthSessionRecord>,
) -> AuthenticationResult<crate::authentication::AuthSessionRecord> {
    let mut last_error = AuthenticationError::Rejected("missing session credential");
    for credential in credentials {
        match authenticate(&credential) {
            Ok(session) => return Ok(session),
            Err(error @ AuthenticationError::Rejected(_)) => last_error = error,
            Err(error @ AuthenticationError::Infrastructure(_)) => return Err(error),
        }
    }
    Err(last_error)
}

pub(crate) fn authenticate_session_credential(
    credential: &str,
    state: &AppState,
) -> AuthenticationResult<crate::authentication::AuthSessionRecord> {
    let digest = crate::authentication::digest_secret(credential);
    let mut session = state
        .host
        .runtime_db()
        .authentication()
        .find_session(&digest)
        .map_err(AuthenticationError::Infrastructure)?
        .ok_or(AuthenticationError::Rejected("invalid or expired session"))?;
    let config = state.host.config();
    let now = Utc::now();
    let idle_ttl = std::time::Duration::from_secs(config.auth.session.idle_ttl_seconds);
    if !state
        .host
        .session_activity()
        .is_active(&mut session, now, idle_ttl)
    {
        return Err(AuthenticationError::Rejected(
            "session is expired or revoked",
        ));
    }
    if state
        .host
        .runtime_db()
        .authentication()
        .find_user_by_id(&session.user_id)
        .map_err(AuthenticationError::Infrastructure)?
        .is_some_and(|user| user.disabled_at.is_some())
    {
        state.host.session_activity().forget(&digest);
        return Err(AuthenticationError::Rejected("session user is disabled"));
    }
    if !state
        .host
        .session_activity()
        .touch(&mut session, now, idle_ttl)
    {
        return Err(AuthenticationError::Rejected(
            "session is expired or revoked",
        ));
    }
    Ok(session)
}

/// Identity resolved for a control-plane request, used for message attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ControlActor {
    /// Authenticated user from an OIDC session.
    User {
        user_id: String,
        auth_method: String,
        display_name: Option<String>,
    },
    /// Stable local control identity for static-token deployments. Deliberately
    /// not user-scoped: the static token is a shared control credential.
    LocalControl,
}

impl ControlActor {
    pub(crate) fn principal_id(&self) -> String {
        match self {
            ControlActor::User { user_id, .. } => user_id.clone(),
            ControlActor::LocalControl => "control".to_string(),
        }
    }

    /// Build the operator message origin for this actor. The display name is
    /// snapshotted at send time so persisted messages stay self-contained.
    pub(crate) fn operator_origin(&self) -> MessageOrigin {
        match self {
            ControlActor::User { user_id, .. } => MessageOrigin::Operator {
                actor_id: Some(user_id.clone()),
                actor_display_name: self.display_name_or_fallback(),
            },
            ControlActor::LocalControl => MessageOrigin::Operator {
                actor_id: Some("control".to_string()),
                actor_display_name: None,
            },
        }
    }

    /// Display name snapshot shared by message attribution and the
    /// current-user view. Falls back to the stable user id so multi-user
    /// attribution is always visible; the local control identity has no
    /// display name by design.
    pub(crate) fn display_name_or_fallback(&self) -> Option<String> {
        match self {
            ControlActor::User {
                user_id,
                display_name,
                ..
            } => Some(display_name.clone().unwrap_or_else(|| user_id.clone())),
            ControlActor::LocalControl => None,
        }
    }
}

/// Resolve the authenticated identity behind a control-plane request.
/// `authorize_control` remains the gate; this answers *who* is acting so the
/// enqueued message can carry user-level attribution.
pub(crate) fn control_actor(
    headers: &HeaderMap,
    state: &AppState,
) -> AuthenticationResult<ControlActor> {
    if state.uses_trusted_local_admission() {
        return Ok(ControlActor::LocalControl);
    }
    let config = state.host.config();
    if config.auth.mode == crate::authentication::AuthenticationMode::Local {
        // Local auth always attributes work to the shared control identity.
        // A supplied session still has to be active; only the configured
        // static token bypasses session lookup.
        if headers.contains_key(AUTHORIZATION) || cookie_session_credential(headers).is_some() {
            let uses_static_token = bearer_session_credential(headers).as_deref()
                == config.control_token.as_deref()
                && cookie_session_credential(headers).is_none();
            if !uses_static_token {
                authenticate_session(headers, state)?;
            }
        }
        return Ok(ControlActor::LocalControl);
    }
    if headers.contains_key(AUTHORIZATION) || cookie_session_credential(headers).is_some() {
        let session = authenticate_session(headers, state)?;
        let user = state
            .host
            .runtime_db()
            .authentication()
            .find_user_by_id(&session.user_id)
            .map_err(AuthenticationError::Infrastructure)?
            .ok_or(AuthenticationError::Rejected(
                "authenticated user not found",
            ))?;
        return Ok(ControlActor::User {
            user_id: user.user_id,
            auth_method: session.auth_method,
            display_name: user.display_name,
        });
    }
    Ok(ControlActor::LocalControl)
}

async fn session_auth_middleware(
    State(state): State<Arc<AppState>>,
    request: AxumRequest<Body>,
    next: Next,
) -> AxumResponse {
    let path = request.uri().path();
    let api_path = path.strip_prefix("/api").unwrap_or(path);
    let anonymous = matches!(
        api_path,
        "/auth/oidc/start"
            | "/auth/oidc/native/start"
            | "/auth/oidc/callback"
            | "/auth/method"
            | "/auth/device/start"
            | "/auth/device/poll"
            | "/auth/device/cancel"
            | "/auth/session/exchange"
            | "/auth/session/exchange/native"
            | "/auth/pairing/redeem"
            | "/auth/pairing/redeem/native"
            | "/login"
    ) || api_path.starts_with("/callbacks/")
        || api_path.starts_with("/inbox/webhooks/");

    if !state.uses_trusted_local_admission()
        && state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc
        && !anonymous
    {
        if let Err(error) = authenticate_session(request.headers(), &state) {
            return authentication_error_response(error).into_response();
        }
    }

    next.run(request).await
}

async fn bootstrap_guard_middleware(
    State(state): State<Arc<AppState>>,
    request: AxumRequest<Body>,
    next: Next,
) -> AxumResponse {
    if !state.host.bootstrap_mode_active() {
        return next.run(request).await;
    }

    let request_path = request.uri().path();
    let path = request_path.strip_prefix("/api").unwrap_or(request_path);
    let is_device_start = path
        .strip_prefix("/auth/")
        .and_then(|provider| provider.strip_suffix("/device/start"))
        .is_some_and(|provider| !provider.is_empty() && !provider.contains('/'));
    let is_legacy_default_agent_create = state.uses_trusted_local_admission()
        && path
            .strip_prefix("/control/agents/")
            .and_then(|agent_path| agent_path.strip_suffix("/create"))
            .is_some_and(|agent_id| agent_id == state.host.config().default_agent_id);
    let setup_write = matches!(
        request_path,
        "/auth/session/exchange"
            | "/auth/session/exchange/native"
            | "/api/auth/session/exchange"
            | "/api/auth/session/exchange/native"
    ) || path.starts_with("/auth/session/")
        || matches!(
            path,
            "/auth/device/start"
                | "/auth/device/poll"
                | "/auth/device/cancel"
                | "/auth/device/lookup"
                | "/auth/device/decision"
                | "/auth/pairing/issue"
                | "/auth/pairing/redeem"
                | "/auth/pairing/redeem/native"
                | "/models/refresh"
                | "/control/runtime/config"
                | "/control/runtime/credentials"
        )
        || is_device_start
        || path.starts_with("/control/runtime/credentials/")
        || is_legacy_default_agent_create;
    let is_mutation = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );

    if is_mutation && !setup_write {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "bootstrap_required",
                "message": "Holon is waiting for provider credentials and a default model. Complete setup in /settings before running agents or tools.",
            })),
        )
            .into_response();
    }

    next.run(request).await
}

pub(crate) fn require_non_empty(
    value: String,
    field: &str,
) -> Result<String, (StatusCode, Json<Value>)> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(bad_request(format!("{field} must not be empty")));
    }
    Ok(value)
}

pub(crate) fn non_empty_or_generated(value: Option<String>, prefix: &str) -> String {
    value
        .and_then(non_empty_opt)
        .unwrap_or_else(|| crate::ids::runtime_id(prefix))
}

pub(crate) fn non_empty_opt(value: String) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value)
    }
}

pub(crate) fn non_empty_str(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub(crate) fn validate_operator_transport_delivery_auth(
    mut auth: OperatorTransportDeliveryAuth,
) -> Result<OperatorTransportDeliveryAuth, (StatusCode, Json<Value>)> {
    match auth.kind {
        OperatorTransportDeliveryAuthKind::Bearer => {
            let Some(token) = auth.bearer_token.take().and_then(non_empty_opt) else {
                return Err(bad_request(
                    "delivery_auth.bearer_token must be non-empty when kind is bearer",
                ));
            };
            auth.bearer_token = Some(token);
            Ok(auth)
        }
        OperatorTransportDeliveryAuthKind::Hmac => Err(bad_request(
            "delivery_auth.kind=hmac is not supported until HMAC signing is implemented",
        )),
    }
}

pub(crate) fn auth_required(reason: impl Into<String>) -> (StatusCode, Json<Value>) {
    let reason = reason.into();
    let auth_reason_code = auth_error_code(&reason);
    http_error(
        StatusCode::UNAUTHORIZED,
        HttpErrorEnvelope::new("auth_required", reason)
            .context("auth_reason_code", auth_reason_code)
            .hint("retry with an Authorization: Bearer <session> header or session cookie"),
    )
}

fn auth_error_code(reason: &str) -> &'static str {
    match reason {
        "invalid or expired session" => "session_invalid_or_expired",
        "session is expired or revoked" => "session_expired_or_revoked",
        "session user is disabled" => "session_user_disabled",
        "invalid static token" => "invalid_static_token",
        "invalid or expired pairing ticket" => "pairing_invalid_or_expired",
        _ => "auth_required",
    }
}

pub(crate) fn task_lifecycle_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    error_response(error)
}

pub(crate) fn work_item_lifecycle_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    error_response(error)
}

pub(crate) fn agent_model_override_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    if error.is::<crate::config::ServiceTierValidationError>() {
        return bad_request(error.to_string());
    }
    match error.downcast::<crate::model_catalog::ReasoningEffortValidationError>() {
        Ok(error) => bad_request(error.to_string()),
        Err(error) => error_response(error),
    }
}

pub(crate) fn normalize_optional_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|inner| {
        let trimmed = inner.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    })
}

pub(crate) fn parse_blocked_by_mutation(
    value: Value,
) -> Result<Option<String>, (StatusCode, Json<Value>)> {
    match value {
        Value::Null => Ok(None),
        Value::String(inner) => {
            let trimmed = inner.trim().to_string();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
        _ => Err(bad_request("blocked_by must be a string or null")),
    }
}

pub(crate) fn stopped_agent_conflict(
    reason: impl Into<String>,
    agent_id: impl Into<String>,
) -> (StatusCode, Json<Value>) {
    let agent_id = agent_id.into();
    let hint = format!(
        "start with `holon agent start {}` or POST /control/agents/{}/control with JSON body {{\"action\":\"start\"}}",
        agent_id, agent_id
    );
    http_error(
        StatusCode::CONFLICT,
        HttpErrorEnvelope::new("agent_stopped", reason)
            .hint(hint)
            .extension("agent_id", agent_id),
    )
}

#[derive(Clone, Copy)]
enum AgentReadSurface {
    State,
    EventPage,
}

fn agent_read_access_error(
    agent_id: &str,
    surface: AgentReadSurface,
    error: PublicAgentError,
) -> (StatusCode, Json<Value>) {
    use crate::runtime::mutation_owner::MutationOwnerError;

    if let PublicAgentError::Runtime(error) = &error {
        if let Some(MutationOwnerError::NeedsReconcile(key)) =
            error.downcast_ref::<MutationOwnerError>()
        {
            let (read_surface, message, hint) = match surface {
                AgentReadSurface::State => (
                    "state",
                    "agent state is temporarily unavailable while a mutation is reconciled",
                    "retry the state read",
                ),
                AgentReadSurface::EventPage => (
                    "events.page",
                    "agent events are temporarily unavailable while a mutation is reconciled",
                    "retry the event page read",
                ),
            };
            warn!(
                agent_id,
                affected_agent_id = %key.agent_id,
                identity_incarnation = key.identity_incarnation,
                read_surface,
                error_kind = "needs_reconcile",
                "Agent read awaiting mutation reconciliation"
            );
            let envelope = HttpErrorEnvelope::new("agent_reconciliation_pending", message)
                .hint(hint)
                .retryable(true)
                .domain(RuntimeErrorDomain::Runtime);
            let response = http_error(StatusCode::SERVICE_UNAVAILABLE, envelope);
            holon_server::error::record_http_error_metadata(
                HttpServerErrorMetadata::new(
                    "read",
                    RuntimeErrorDomain::Runtime,
                    "agent_reconciliation_pending",
                    true,
                    HttpErrorCommitState::NotApplicable,
                )
                .with_agent_id(agent_id)
                .with_identity_incarnation(key.identity_incarnation),
            );
            return response;
        }
    }
    agent_access_error(error)
}

pub(crate) fn agent_access_error(error: PublicAgentError) -> (StatusCode, Json<Value>) {
    match error {
        PublicAgentError::Private { agent_id } => {
            forbidden(format!("agent {} is private", agent_id))
        }
        PublicAgentError::NotFound { agent_id } => {
            not_found(format!("agent {} not found", agent_id))
        }
        PublicAgentError::Deleted { agent_id } => http_error(
            StatusCode::GONE,
            HttpErrorEnvelope::new("agent_deleted", format!("agent {} was deleted", agent_id))
                .extension("agent_id", agent_id),
        ),
        PublicAgentError::Deleting { agent_id } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "agent_deleting",
                format!("agent {} is being deleted", agent_id),
            )
            .extension("agent_id", agent_id),
        ),
        PublicAgentError::DeleteForbidden { agent_id, reason } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("agent_delete_forbidden", reason)
                .extension("agent_id", agent_id),
        ),
        PublicAgentError::IrreversibleCleanupStarted {
            agent_id,
            deletion_id,
            phase,
        } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "irreversible_cleanup_started",
                format!(
                    "agent {agent_id} deletion {deletion_id} crossed the irreversible cleanup boundary at phase {phase:?}; abandon is rejected"
                ),
            )
            .hint("Use the deletion repair/reconcile path or continue the same cleanup job; the identity will never return to Active.")
            .extension("agent_id", agent_id)
            .extension("deletion_id", deletion_id)
            .extension("phase", format!("{phase:?}").to_lowercase()),
        ),
        PublicAgentError::StaleRepairEvidence { agent_id, reason } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("stale_repair_evidence", reason)
                .hint("Run the read-only deletion repair inspection again and apply with the current evidence.")
                .extension("agent_id", agent_id),
        ),
        PublicAgentError::DeletionRepairBlocked {
            agent_id,
            blockers,
            reason,
        } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("deletion_repair_blocked", reason)
                .extension("agent_id", agent_id)
                .extension("blockers", blockers),
        ),
        PublicAgentError::RenameForbidden { agent_id, reason } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("agent_rename_forbidden", reason)
                .extension("agent_id", agent_id),
        ),
        PublicAgentError::PromoteForbidden { agent_id, reason } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("agent_promote_forbidden", reason)
                .extension("agent_id", agent_id),
        ),
        PublicAgentError::PromoteBlocked {
            agent_id,
            blocker,
            reason,
        } => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "agent_promote_blocked",
                format!("agent {agent_id} cannot be promoted right now ({blocker}): {reason}"),
            )
            .hint("Wait for active execution, pending wakes or waits, in-flight invocations, and result settlements to finish, then retry 'holon agent promote' explicitly.")
            .extension("agent_id", agent_id)
            .extension("blocker", blocker),
        ),
        PublicAgentError::InvalidName { agent_id, reason } => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("agent_name_invalid", reason).extension("agent_id", agent_id),
        ),
        PublicAgentError::Stopped { agent_id } => stopped_agent_conflict(
            format!("agent {} is stopped; start first", agent_id),
            agent_id,
        ),
        PublicAgentError::ShuttingDown => http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            HttpErrorEnvelope::new("runtime_shutting_down", "runtime is shutting down")
                .retryable(true),
        ),
        PublicAgentError::Runtime(error) => error_response(error),
    }
}

pub(crate) fn abort_error_response(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    match error.downcast::<CurrentRunAbortError>() {
        Ok(CurrentRunAbortError::StaleRunId {
            requested_run_id,
            current_run_id,
        }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "stale_run_id",
                format!("stale run_id {requested_run_id}; current run is {current_run_id}"),
            )
            .extension("requested_run_id", requested_run_id)
            .extension("current_run_id", current_run_id),
        ),
        Ok(CurrentRunAbortError::NoCurrentRun { agent_id }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "no_current_run",
                format!("agent {agent_id} has no current run to abort"),
            )
            .extension("agent_id", agent_id),
        ),
        Err(error) => error_response(error),
    }
}

pub(crate) fn skill_disable_error_response(
    agent_id: &str,
    compat_uninstall: bool,
    error: anyhow::Error,
) -> (StatusCode, Json<Value>) {
    let command = if compat_uninstall {
        "uninstall"
    } else {
        "disable"
    };
    match error.downcast::<crate::skills::SkillUninstallError>() {
        Ok(crate::skills::SkillUninstallError::InvalidName { name }) => http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new(
                "invalid_skill_name",
                format!(
                    "invalid skill name '{name}': must be a single path component without traversal"
                ),
            )
            .hint("Pass a single skill directory or skill name without path separators or `..`.")
            .extension("agent_id", agent_id)
            .extension("skill_name", name)
            .extension("changed", false),
        ),
        Ok(crate::skills::SkillUninstallError::NotAgentInstalled {
            name,
            effective_source,
            sources,
        }) => {
            let has_user_fallback = sources
                .iter()
                .any(|source| source.scope == crate::types::SkillScope::UserGlobal)
                && effective_source.scope == crate::types::SkillScope::Workspace;
            let (message, hint) = match effective_source.scope {
                crate::types::SkillScope::Workspace if has_user_fallback => (
                    format!(
                        "skill '{name}' is not locally installed for agent '{agent_id}'; it is currently provided by workspace ({}) (and also present in user library). No changes were made because `{command}` only removes agent-local installations.",
                        effective_source.path.display()
                    ),
                    format!(
                        "Run `holon skills list --agent {agent_id}` to inspect active skill sources. Because this skill comes from workspace (with a user library fallback), it cannot be disabled for only this agent; ask a project maintainer to remove it from the workspace (and run `holon skills remove {name}` to remove the shared user copy), or restrict usage in this agent's AGENTS.md (note: this does not revoke service access)."
                    ),
                ),
                crate::types::SkillScope::Workspace => (
                    format!(
                        "skill '{name}' is not locally installed for agent '{agent_id}'; it is currently provided by workspace ({}). No changes were made because `{command}` only removes agent-local installations.",
                        effective_source.path.display()
                    ),
                    format!(
                        "Run `holon skills list --agent {agent_id}` to inspect active skill sources. Because this skill comes from workspace, it cannot be disabled for only this agent; if the project no longer needs it, ask a project maintainer to remove it. To restrict usage only for this agent, document that constraint in this agent's AGENTS.md (note: this does not revoke service access)."
                    ),
                ),
                crate::types::SkillScope::UserGlobal => (
                    format!(
                        "skill '{name}' is not locally installed for agent '{agent_id}'; it is currently provided by user (user_global, {}). No changes were made because `{command}` only removes agent-local installations.",
                        effective_source.path.display()
                    ),
                    format!(
                        "Run `holon skills list --agent {agent_id}` to inspect active skill sources. Because this skill comes from the shared user (user_global) library, `{command}` cannot remove it for only this agent; run `holon skills remove {name}` to remove it from the shared user library, or restrict usage in this agent's AGENTS.md (note: this does not revoke service access)."
                    ),
                ),
                crate::types::SkillScope::Agent => (
                    format!(
                        "skill '{name}' is not locally installed for agent '{agent_id}'. No changes were made because `{command}` only removes agent-local installations."
                    ),
                    format!("Run `holon skills list --agent {agent_id}` to inspect active skill sources."),
                ),
            };
            http_error(
                StatusCode::CONFLICT,
                HttpErrorEnvelope::new("skill_not_agent_installed", message)
                    .hint(hint)
                    .extension("agent_id", agent_id)
                    .extension("skill_name", name)
                    .extension("effective_scope", json!(effective_source.scope))
                    .extension(
                        "effective_path",
                        effective_source.path.to_string_lossy().to_string(),
                    )
                    .extension("sources", json!(sources))
                    .extension("changed", false),
            )
        }
        Ok(crate::skills::SkillUninstallError::NotFound { name }) => http_error(
            StatusCode::NOT_FOUND,
            HttpErrorEnvelope::new(
                "skill_not_found",
                format!(
                    "skill '{name}' is not locally installed for agent '{agent_id}' and has no effective discovery source; no changes were made"
                ),
            )
            .hint(format!(
                "Run `holon skills list --agent {agent_id}` to check discoverable skills for this agent."
            ))
            .extension("agent_id", agent_id)
            .extension("skill_name", name)
            .extension("changed", false),
        ),
        Ok(crate::skills::SkillUninstallError::AmbiguousLocalRoots { name, destinations }) => {
            let paths = destinations
                .iter()
                .map(|path| path.to_string_lossy().to_string())
                .collect::<Vec<_>>();
            http_error(
                StatusCode::CONFLICT,
                HttpErrorEnvelope::new(
                    "ambiguous_skill_installation",
                    format!(
                        "skill '{name}' is installed in multiple agent skill roots for agent '{agent_id}': {}; no changes were made",
                        paths.join(", ")
                    ),
                )
                .hint(
                    "Remove the duplicate local directories manually so at most one agent-local installation remains.",
                )
                .extension("agent_id", agent_id)
                .extension("skill_name", name)
                .extension("destinations", paths)
                .extension("changed", false),
            )
        }
        Ok(crate::skills::SkillUninstallError::InvalidLocalInstallation { name, destination }) => {
            http_error(
                StatusCode::CONFLICT,
                HttpErrorEnvelope::new(
                    "invalid_skill_installation",
                    format!(
                        "path '{}' for skill '{name}' in agent '{agent_id}' does not appear to be a skill installation (missing SKILL.md); no changes were made",
                        destination.display()
                    ),
                )
                .hint("Inspect the path manually before removing it.")
                .extension("agent_id", agent_id)
                .extension("skill_name", name)
                .extension("destination", destination.to_string_lossy().to_string())
                .extension("changed", false),
            )
        }
        Err(error) => error_response(error),
    }
}

pub(crate) fn skill_install_error_response(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    if let Some(limit) = error.downcast_ref::<holon_github::client::RateLimit>() {
        return github_rate_limit_response(limit, "remote_skill_rate_limited");
    }
    if let Some(failed) = error.downcast_ref::<crate::skills::RemoteSkillArchiveFetchFailed>() {
        return http_error(
            StatusCode::BAD_GATEWAY,
            HttpErrorEnvelope::new("remote_skill_install_failed", failed.to_string())
                .retryable(failed.retryable())
                .hint(failed.recovery_hint())
                .extension("package", failed.package.clone())
                .extension("exit_status", Value::Null)
                .extension("stdout", "")
                .extension("stderr", failed.cause.clone()),
        );
    }
    match error.downcast::<crate::skills::SkillInstallConflict>() {
        Ok(conflict) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("skill_already_installed", conflict.to_string())
                .hint("uninstall the existing skill first or choose a different skill name")
                .extension("skill_name", conflict.skill_name)
                .extension(
                    "destination",
                    conflict.destination.to_string_lossy().to_string(),
                ),
        ),
        Err(error) => match error.downcast::<crate::skills::RemoteSkillInstallFailed>() {
            Ok(failed) => http_error(
                if failed.status == Some(404) {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::BAD_GATEWAY
                },
                remote_skill_install_failed_envelope(failed),
            ),
            Err(error) => match error.downcast::<crate::skills::RemoteSkillInstallTimedOut>() {
                Ok(timeout) => http_error(
                    StatusCode::GATEWAY_TIMEOUT,
                    HttpErrorEnvelope::new("remote_skill_install_timeout", timeout.to_string())
                        .extension("package", timeout.package)
                        .extension("timeout_seconds", timeout.timeout_seconds),
                ),
                Err(error) => error_response(error),
            },
        },
    }
}

fn remote_skill_install_failed_envelope(
    failed: crate::skills::RemoteSkillInstallFailed,
) -> HttpErrorEnvelope {
    if failed.status == Some(404) {
        let package = failed.package;
        return HttpErrorEnvelope::new("remote_skill_not_found", format!(
            "remote skill '{package}' was not found; for multi-skill GitHub repositories, specify a skill name such as '{package}@<skill>' or fill the Skill field"
        ))
        .hint("browse the repository's skills/ directory and install one concrete skill")
        .extension("package", package)
        .extension("exit_status", 404)
        .extension("stdout", failed.stdout)
        .extension("stderr", failed.stderr);
    }

    HttpErrorEnvelope::new("remote_skill_install_failed", failed.to_string())
        .extension("package", failed.package)
        .extension("exit_status", failed.status)
        .extension("stdout", failed.stdout)
        .extension("stderr", failed.stderr)
}

pub(crate) fn error_response(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    error_response_with_context(error, "handler", None, None, None, None)
}

pub(crate) fn error_response_with_context(
    error: anyhow::Error,
    stage: &'static str,
    commit_state_override: Option<HttpErrorCommitState>,
    agent_id: Option<&str>,
    identity_incarnation: Option<u64>,
    delivery_id: Option<&str>,
) -> (StatusCode, Json<Value>) {
    if let Some(quarantined) = error.downcast_ref::<crate::host::AgentQuarantined>() {
        let response = http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            HttpErrorEnvelope::new(
                "agent_quarantined",
                "target agent is temporarily unavailable",
            )
            .domain(RuntimeErrorDomain::Runtime)
            .retryable(true),
        );
        let mut metadata = HttpServerErrorMetadata::new(
            stage,
            RuntimeErrorDomain::Runtime,
            "agent_quarantined",
            true,
            commit_state_override.unwrap_or(HttpErrorCommitState::DefinitelyNotCommitted),
        )
        .with_agent_id(&quarantined.agent_id)
        .with_identity_incarnation(quarantined.incarnation);
        if let Some(delivery_id) = delivery_id {
            metadata = metadata.with_delivery_id(delivery_id);
        }
        holon_server::error::record_http_error_metadata(metadata);
        return response;
    }
    if let Some(limit) = error.downcast_ref::<holon_github::client::RateLimit>() {
        return github_rate_limit_response(limit, "github_rate_limited");
    }
    let descriptor = describe_runtime_error(&error);
    let status = runtime_error_status(&descriptor);
    let envelope = HttpErrorEnvelope::from_descriptor(descriptor);
    let mut metadata = status
        .is_server_error()
        .then(|| HttpServerErrorMetadata::from_envelope(&envelope));
    let response = http_error(status, envelope);
    if let Some(mut metadata) = metadata.take() {
        if stage != "handler" || metadata.stage == "handler" {
            metadata.stage = stage.to_owned();
        }
        if let Some(commit_state) = commit_state_override {
            metadata.commit_state = commit_state;
        }
        if metadata.agent_id.is_none() {
            if let Some(agent_id) = agent_id {
                metadata = metadata.with_agent_id(agent_id);
            }
        }
        if metadata.identity_incarnation.is_none() {
            if let Some(incarnation) = identity_incarnation {
                metadata = metadata.with_identity_incarnation(incarnation);
            }
        }
        if metadata.delivery_id.is_none() {
            if let Some(delivery_id) = delivery_id {
                metadata = metadata.with_delivery_id(delivery_id);
            }
        }
        holon_server::error::record_http_error_metadata(metadata);
    }
    response
}

fn github_rate_limit_response(
    limit: &holon_github::client::RateLimit,
    code: &str,
) -> (StatusCode, Json<Value>) {
    use holon_github::client::{AuthSource, RateLimitKind};

    let mut envelope = HttpErrorEnvelope::new(code, limit.to_string())
        .hint(limit.recovery_hint())
        .retryable(true)
        .extension("upstream_status", limit.upstream_status)
        .extension(
            "rate_limit_kind",
            match limit.kind {
                RateLimitKind::Primary => "primary",
                RateLimitKind::Secondary => "secondary",
                RateLimitKind::Unknown => "unknown",
            },
        )
        .extension(
            "auth_source",
            match limit.auth_source {
                AuthSource::Anonymous => "anonymous",
                AuthSource::Configured => "configured",
                AuthSource::Environment => "environment",
                AuthSource::Gh => "gh",
            },
        )
        .domain(RuntimeErrorDomain::Http);
    if let Some(seconds) = limit.retry_after_seconds {
        envelope = envelope.extension("retry_after_seconds", seconds);
    }
    if let Some(reset_at) = &limit.reset_at {
        envelope = envelope.extension("reset_at", reset_at.clone());
    }
    http_error(StatusCode::TOO_MANY_REQUESTS, envelope)
}

#[cfg(test)]
mod subagent_observability_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod runtime_integration_tests;
