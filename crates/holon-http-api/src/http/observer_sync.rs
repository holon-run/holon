//! Observer-sync HTTP contract surface and roster snapshot handler.
//!
//! Implements the contract surface of
//! `docs/rfcs/observer-sync-agent-summary-and-read-markers.md` (S0):
//! snapshot DTOs, projection-effect classification, the rich cursor error
//! shape, and the capability evaluator, plus the S4 roster snapshot
//! handler and the S5 per-Agent projection snapshot handler. A capability
//! is advertised only after its durable verification
//! succeeds, so route registration alone never serves a snapshot contract.

pub(crate) use holon_client::wire::{
    AgentEventWindow, AgentLatestBrief, AgentRosterEntry, AgentRosterSnapshot,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use super::serialize_json;
use crate::diagnostics;
#[cfg(test)]
use crate::host::LATEST_BRIEF_PREVIEW_MAX_UTF8_BYTES;
use crate::types::{AgentListEntry, WorkItemPlanStatus, WorkItemState};
// The projection-effect classification lives with the runtime event registry
// (its source of truth); re-exported here to keep the S0 contract surface.
use super::{
    authentication_error_response, authorize_remote_access, error_response, http_error,
    projection_gate_error_response, traced_json_bytes, traced_json_bytes_with_stale_marker,
    AppState, AxumResponse, HttpErrorEnvelope, IntoResponse, ProjectionFailure,
    ProjectionGateError, ProjectionKey,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use crate::runtime_event::ProjectionEffect;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use holon_client::wire::{SubagentListItem, SubagentListPage};

#[derive(Debug, Deserialize)]
pub struct SubagentQuery {
    #[serde(default)]
    filter: crate::host::SubagentFilter,
    limit: Option<usize>,
    cursor: Option<String>,
}

pub async fn subagents(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<SubagentQuery>, axum::extract::rejection::QueryRejection>,
) -> AxumResponse {
    use crate::host::SubagentFilter;
    const ROUTE: &str = "/agents/{agent_id}/subagents";
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let invalid = |message| {
        http_error(
            StatusCode::BAD_REQUEST,
            HttpErrorEnvelope::new("invalid_argument", message),
        )
        .into_response()
    };
    let Ok(Query(query)) = query else {
        return invalid("invalid subagent list query");
    };
    let limit = query.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return invalid("subagent list limit must be between 1 and 100");
    }
    let filter = match query.filter {
        SubagentFilter::Folded => "folded",
        SubagentFilter::Active => "active",
        SubagentFilter::All => "all",
    };
    let after = if let Some(cursor) = query.cursor.as_deref() {
        type Cursor = (u8, String, String, DateTime<Utc>, String);
        let Some((1, parent, cursor_filter, at, id)) = (cursor.len() <= 2048)
            .then(|| URL_SAFE_NO_PAD.decode(cursor).ok())
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Cursor>(&bytes).ok())
        else {
            return invalid("invalid subagent list cursor");
        };
        if parent != agent_id || cursor_filter != filter || id.is_empty() {
            return invalid("cursor does not match the requested subagent list");
        }
        Some((at, id))
    } else {
        None
    };
    let host = state.host.clone();
    let budget = super::projection_gate::DEFAULT_BUILD_BUDGET;
    let deadline = tokio::time::Instant::now() + budget;
    let key = ProjectionKey::Subagents(
        agent_id.clone(),
        format!(
            "{filter}:{limit}:{}",
            query.cursor.as_deref().unwrap_or_default()
        ),
    );
    let result = state
        .projection_gate
        .run_owned(key, deadline, budget, move |context| async move {
            context
                .blocking(move |scope| {
                    let db = host.runtime_db().with_read_scope(scope);
                    let page = host
                        .subagent_list_page_scoped(&db, &agent_id, query.filter, limit, after)
                        .map_err(error_response)
                        .map_err(ProjectionFailure::from)?
                        .ok_or_else(|| {
                            ProjectionFailure::from(http_error(
                                StatusCode::NOT_FOUND,
                                HttpErrorEnvelope::new("not_found", "agent not found"),
                            ))
                        })?;
                    let next_cursor = page
                        .next_key
                        .map(|(at, id)| {
                            serde_json::to_vec(&(1_u8, agent_id, filter, at, id))
                                .map(|wire| URL_SAFE_NO_PAD.encode(wire))
                        })
                        .transpose()
                        .map_err(|error| ProjectionFailure::from(error_response(error.into())))?;
                    let response = SubagentListPage {
                        subagents: page
                            .subagents
                            .into_iter()
                            .map(|item| SubagentListItem {
                                identity: item.identity,
                                status: item.status,
                                scheduling_posture: item.scheduling_posture,
                                latest_brief: item.latest_brief.map(|brief| AgentLatestBrief {
                                    brief_id: brief.brief_id,
                                    created_event_seq: brief.created_event_seq,
                                    created_at: brief.created_at,
                                    preview: brief.preview,
                                }),
                                updated_at: item.updated_at,
                                direct_supervisor_agent_id: item.direct_supervisor_agent_id,
                            })
                            .collect(),
                        limit,
                        next_cursor,
                    };
                    let bytes = serde_json::to_vec(&response)
                        .map_err(|error| ProjectionFailure::from(error_response(error.into())))?;
                    db.check_read_scope()
                        .map_err(error_response)
                        .map_err(ProjectionFailure::from)?;
                    Ok(bytes.into())
                })
                .await?
        })
        .await;
    match result {
        Ok(bytes) => traced_json_bytes(ROUTE, started_at, bytes),
        Err(error) => projection_gate_error_response(ROUTE, error),
    }
}

#[cfg(test)]
#[path = "observer_sync/projection_decode_tests.rs"]
mod projection_decode_tests;

#[cfg(test)]
#[path = "observer_sync/brief_linkage_recovery_tests.rs"]
mod brief_linkage_recovery_tests;

#[cfg(test)]
#[path = "observer_sync/projection_effect_redaction_tests.rs"]
mod projection_effect_redaction_tests;

pub(crate) const ROSTER_SNAPSHOT_CAPABILITY: &str = "agents.roster-snapshot.v1";
pub(crate) const PROJECTION_SNAPSHOT_CAPABILITY: &str = "agents.projection-snapshot.v1";
pub(crate) const CONVERSATION_READ_CAPABILITY: &str = "agents.conversation-read.v1";
pub(crate) const CONVERSATION_INCARNATION_CAPABILITY: &str = "agents.conversation-incarnation.v1";
pub(crate) const CONVERSATION_LOCATE_CAPABILITY: &str = "agents.conversation-locate.v1";
pub(crate) const CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY: &str =
    "agents.conversation-history-bidirectional.v1";
pub(crate) const PROJECTION_EFFECT_CAPABILITY: &str = "events.projection-effect.v1";
pub(crate) const ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY: &str = "briefs.atomic-created-event.v1";

pub(crate) const AGENT_ROSTER_SNAPSHOT_CONTRACT_VERSION: u32 = 1;
pub(crate) const AGENT_PROJECTION_SNAPSHOT_CONTRACT_VERSION: u32 = 2;

/// Durable verification results required before any observer-sync capability
/// may be advertised. Each field is the outcome of a stored verification
/// against the current runtime database, not a route or schema existence
/// check. S1 introduces the verification source; until then every capability
/// stays disabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ObserverSyncCapabilityVerification {
    /// Stable `runtime_id` and current `event_log_epoch` are persisted and
    /// survived the latest reopen check.
    pub(crate) runtime_identity_stable: bool,
    /// Agent identity reservation/tombstones are durable; a retired id is
    /// never implicitly reused and can only return through the audited
    /// reincarnation path after a fully completed deletion.
    pub(crate) agent_identity_reserved: bool,
    /// Roster snapshot consistent read view, authorization, all-or-nothing
    /// failure, and limit tests passed for this database.
    pub(crate) roster_snapshot_verified: bool,
    /// Per-Agent projection snapshot consistency boundary and fault tests
    /// passed for this database.
    pub(crate) projection_snapshot_verified: bool,
    /// Every served event family is classified in the event registry
    /// inventory (page, SSE, and history).
    pub(crate) event_projection_effect_complete: bool,
    /// Every Brief publication path commits record plus unique
    /// `brief_created` event atomically (or via durable outbox) and the
    /// historical backfill is unambiguous.
    pub(crate) brief_atomic_linkage_verified: bool,
    /// Every conversation source has canonical ownership, monotonic revision,
    /// and atomic source-event coverage.
    pub(crate) conversation_read_verified: bool,
}

/// Evaluates the five observer-sync capabilities independently. Snapshot
/// capabilities additionally require stable runtime and Agent identity
/// verification because their responses anchor browser cache partitions to
/// `(runtime_id, visibility_scope_id, event_log_epoch)`.
pub(crate) fn advertised_observer_sync_capabilities(
    verification: &ObserverSyncCapabilityVerification,
) -> Vec<&'static str> {
    let mut capabilities = Vec::new();
    if verification.runtime_identity_stable
        && verification.agent_identity_reserved
        && verification.roster_snapshot_verified
    {
        capabilities.push(ROSTER_SNAPSHOT_CAPABILITY);
    }
    if verification.runtime_identity_stable
        && verification.agent_identity_reserved
        && verification.projection_snapshot_verified
    {
        capabilities.push(PROJECTION_SNAPSHOT_CAPABILITY);
    }
    // `events.projection-effect.v1` is guaranteed per delivered event by the
    // runtime classification contract (#5808): every page and SSE frame
    // carries a projection effect or the affected Agent is blocked before the
    // unsafe event. It no longer depends on the whole-inventory proof.
    capabilities.push(PROJECTION_EFFECT_CAPABILITY);
    if verification.brief_atomic_linkage_verified {
        capabilities.push(ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY);
    }
    capabilities.push(CONVERSATION_READ_CAPABILITY);
    capabilities.push(CONVERSATION_INCARNATION_CAPABILITY);
    capabilities.push(CONVERSATION_LOCATE_CAPABILITY);
    capabilities.push(CONVERSATION_HISTORY_BIDIRECTIONAL_CAPABILITY);
    capabilities
}

/// Per-Agent canonical projection snapshot at one consistency boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct AgentProjectionSnapshot {
    pub(crate) contract_version: u32,
    pub(crate) runtime_id: String,
    pub(crate) event_log_epoch: String,
    pub(crate) visibility_scope_id: String,
    pub(crate) agent_id: String,
    /// Every event with `event_seq <= snapshot_through_seq` that affects the
    /// current canonical state is already reflected in `projection`.
    pub(crate) snapshot_through_seq: u64,
    /// May be greater than `snapshot_through_seq`; names a committed event
    /// available through the event page.
    pub(crate) event_head_seq: u64,
    pub(crate) oldest_retained_seq: u64,
    pub(crate) projection: AgentCanonicalProjection,
}

/// First concrete `AgentCanonicalProjection`: compact current state plus
/// stable revision anchors only. It deliberately excludes verbose timelines
/// and full transcript/message history (see
/// `docs/implementation-decisions/104-agent-canonical-projection-v1-boundary.md`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct AgentCanonicalProjection {
    /// Lifecycle, posture, and compact card facts.
    pub(crate) agent: AgentListEntry,
    /// Independent canonical relation and policy axes. Missing normalized
    /// records fall back through one explicit legacy compatibility mapper.
    pub(crate) relations: crate::types::AgentCanonicalRelationsProjection,
    /// Current focused/open WorkItem anchor; `null` when none exists.
    pub(crate) current_work_item: Option<AgentWorkItemAnchor>,
    pub(crate) conversation: ConversationRevisionAnchors,
    pub(crate) latest_brief: Option<AgentLatestBrief>,
    /// Records deleted at or before the snapshot boundary. They terminate
    /// pending hydration without fetching a record that no longer exists.
    #[serde(default)]
    pub(crate) hydration_tombstones: Vec<AgentHydrationKey>,
    /// Records referenced by the projection but still resolvable through the
    /// batch record APIs.
    #[serde(default)]
    pub(crate) hydration_references: Vec<AgentHydrationKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct AgentWorkItemAnchor {
    pub(crate) work_item_id: String,
    pub(crate) state: WorkItemState,
    pub(crate) plan_status: WorkItemPlanStatus,
    /// Canonical WorkItem revision at the snapshot boundary.
    pub(crate) revision: u64,
    pub(crate) updated_at: DateTime<Utc>,
}

/// Latest-record anchors for conversation families whose canonical records
/// carry no per-record revision counter. Combined with replayed events they
/// let a client decide whether a local record is current at the boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct ConversationRevisionAnchors {
    pub(crate) latest_message_id: Option<String>,
    pub(crate) latest_transcript_entry_id: Option<String>,
}

/// Identifies one canonical record for hydration termination or resolution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AgentHydrationKey {
    pub(crate) record_kind: ObserverSyncRecordKind,
    pub(crate) record_id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObserverSyncRecordKind {
    Message,
    Brief,
    TranscriptEntry,
}

/// Rich `cursor_not_found` body for event pages and SSE. `event_log_epoch`,
/// `oldest_retained_seq`, and `event_head_seq` must come from one committed
/// read view so clients can distinguish a retained-prefix gap from an epoch
/// change and select the correct reset path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct RichCursorNotFoundError {
    pub(crate) ok: bool,
    pub(crate) error: String,
    pub(crate) code: String,
    pub(crate) after_seq: u64,
    pub(crate) event_log_epoch: String,
    pub(crate) oldest_retained_seq: u64,
    pub(crate) event_head_seq: u64,
}

/// First-version hard limits for the roster snapshot response. When the
/// deployment outgrows them, pagination bound to a server-pinned snapshot
/// token replaces them; independently read pages cannot form a roster.
pub(crate) const ROSTER_SNAPSHOT_MAX_AGENTS: usize = 512;
pub(crate) const ROSTER_SNAPSHOT_MAX_SERIALIZED_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const ROSTER_SNAPSHOT_ASSEMBLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Principal and entitlement used to derive the observer scope while the
/// control token is required (and therefore presented); local
/// unauthenticated mode keeps the runtime-local public scope.
pub(crate) const CONTROL_SCOPE_PRINCIPAL: &str = "control-token";
pub(crate) const CONTROL_SCOPE_ENTITLEMENT: &str = "control";

#[derive(Debug, Clone)]
pub(crate) struct RosterSnapshotLimits {
    pub max_agents: usize,
    pub max_serialized_bytes: usize,
    pub timeout: Duration,
}

impl Default for RosterSnapshotLimits {
    fn default() -> Self {
        Self {
            max_agents: ROSTER_SNAPSHOT_MAX_AGENTS,
            max_serialized_bytes: ROSTER_SNAPSHOT_MAX_SERIALIZED_BYTES,
            timeout: ROSTER_SNAPSHOT_ASSEMBLY_TIMEOUT,
        }
    }
}

/// First-version hard limits for one per-Agent projection snapshot
/// response. A snapshot is one Agent's compact projection, so the byte
/// budget is well below the roster's; the timeout bounds the committed
/// read view plus assembly.
pub(crate) const PROJECTION_SNAPSHOT_MAX_SERIALIZED_BYTES: usize = 1024 * 1024;
pub(crate) const PROJECTION_SNAPSHOT_ASSEMBLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(crate) struct ProjectionSnapshotLimits {
    pub max_serialized_bytes: usize,
    pub timeout: Duration,
}

impl Default for ProjectionSnapshotLimits {
    fn default() -> Self {
        Self {
            max_serialized_bytes: PROJECTION_SNAPSHOT_MAX_SERIALIZED_BYTES,
            timeout: PROJECTION_SNAPSHOT_ASSEMBLY_TIMEOUT,
        }
    }
}

/// `GET /api/agents/snapshot`: the authoritative roster snapshot. The
/// handler does authorization, the capability gate, hard limits, and
/// serialization only; membership and anchors come from one committed
/// database read view assembled by the host. The response is
/// all-or-nothing: one unassemblable Agent fails the whole request.
pub async fn agent_roster_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let (principal, entitlement) = match observer_principal_and_entitlement(&headers, &state) {
        Ok(authority) => authority,
        Err(error) => return authentication_error_response(error).into_response(),
    };
    let budget = state.roster_snapshot_limits.timeout;
    let deadline = tokio::time::Instant::now() + budget;
    let verification =
        match super::agents::load_observer_sync_verification_scoped(&state, deadline).await {
            Ok(verification) => verification,
            Err(error) => {
                diagnostics::record_roster_snapshot_failure();
                return projection_gate_error_response("/agents/snapshot", error.into());
            }
        };
    if !advertised_observer_sync_capabilities(&verification).contains(&ROSTER_SNAPSHOT_CAPABILITY) {
        tracing::warn!(
            capability = "agents.roster-snapshot.v1",
            runtime_identity_stable = verification.runtime_identity_stable,
            agent_identity_reserved = verification.agent_identity_reserved,
            roster_snapshot_verified = verification.roster_snapshot_verified,
            "observer-sync capability gate rejected the request; the durable \
             verification for this database is failing (see \
             observer_sync_capability_verifications rows)"
        );
        diagnostics::record_roster_snapshot_failure();
        return http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            HttpErrorEnvelope::new(
                "capability_unavailable",
                "the agents.roster-snapshot.v1 capability is not verified for this database",
            )
            .hint("see the handshake capabilities; route registration alone never serves this contract"),
        )
        .into_response();
    }
    let gate_state = Arc::clone(&state);
    let key = ProjectionKey::AgentsRosterSnapshot(principal.clone());
    let result = state
        .projection_gate
        .run_owned(key, deadline, budget, move |context| async move {
            context
                .blocking(move |scope| {
                    let limits = gate_state.roster_snapshot_limits.clone();
                    let host = gate_state.host.clone();
                    let db = host.runtime_db().with_read_scope(scope);
                    let snapshot = host
                        .agent_roster_snapshot_scoped(&db)
                        .map_err(error_response)
                        .map_err(ProjectionFailure::from)?;
                    if snapshot.agents.len() > limits.max_agents {
                        return Err(ProjectionFailure::from(http_error(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            HttpErrorEnvelope::new(
                                "roster_snapshot_too_large",
                                "roster snapshot exceeds the maximum Agent count for one response",
                            )
                            .extension("agent_count", snapshot.agents.len())
                            .extension("max_agents", limits.max_agents),
                        )));
                    }
                    let visibility_scope_id = observer_visibility_scope_for(
                        &snapshot.runtime_id,
                        &principal,
                        entitlement,
                        snapshot.visibility_policy_generation,
                    );
                    let snapshot = AgentRosterSnapshot {
                        contract_version: AGENT_ROSTER_SNAPSHOT_CONTRACT_VERSION,
                        runtime_id: snapshot.runtime_id,
                        event_log_epoch: snapshot.event_log_epoch,
                        visibility_scope_id,
                        agents: snapshot
                            .agents
                            .into_iter()
                            .map(|entry| AgentRosterEntry {
                                agent: entry.agent,
                                event_window: AgentEventWindow {
                                    event_head_seq: entry.event_head_seq,
                                    oldest_retained_seq: entry.oldest_retained_seq,
                                },
                                latest_brief: entry.latest_brief.map(|brief| AgentLatestBrief {
                                    brief_id: brief.brief_id,
                                    created_event_seq: brief.created_event_seq,
                                    created_at: brief.created_at,
                                    preview: brief.preview,
                                }),
                            })
                            .collect(),
                    };
                    let agent_count = snapshot.agents.len();
                    let bytes = crate::host::observer_json_bytes(&snapshot)
                        .map_err(error_response)
                        .map_err(ProjectionFailure::from)?;
                    if bytes.len() > limits.max_serialized_bytes {
                        return Err(ProjectionFailure::from(http_error(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            HttpErrorEnvelope::new(
                                "roster_snapshot_too_large",
                                "roster snapshot exceeds the maximum serialized response size",
                            )
                            .extension("serialized_bytes", bytes.len())
                            .extension("max_serialized_bytes", limits.max_serialized_bytes),
                        )));
                    }
                    diagnostics::record_roster_snapshot(
                        started_at.elapsed(),
                        agent_count,
                        bytes.len(),
                    );
                    db.check_read_scope()
                        .map_err(error_response)
                        .map_err(ProjectionFailure::from)?;
                    Ok(bytes)
                })
                .await?
        })
        .await;
    match result {
        Ok(bytes) => traced_json_bytes("/agents/snapshot", started_at, bytes),
        Err(ProjectionGateError::StaleServed(bytes)) => {
            traced_json_bytes_with_stale_marker("/agents/snapshot", started_at, bytes)
        }
        Err(error) => {
            diagnostics::record_roster_snapshot_failure();
            projection_gate_error_response("/agents/snapshot", error)
        }
    }
}

/// Resolves one authority for snapshots and read cursors. OIDC credentials
/// identify the user, but the scope/cache key never contains the credential,
/// so rotation within the same principal keeps the scope stable.
pub(crate) fn observer_principal_and_entitlement(
    headers: &HeaderMap,
    state: &AppState,
) -> super::AuthenticationResult<(String, &'static str)> {
    if state.host.config().auth.mode == crate::authentication::AuthenticationMode::Oidc {
        let principal = super::control_actor(headers, state)?.principal_id();
        record_observer_principal(&principal);
        Ok((principal, CONTROL_SCOPE_ENTITLEMENT))
    } else {
        let (principal, entitlement) = observer_scope_authority(state);
        record_observer_principal(principal);
        Ok((principal.to_string(), entitlement))
    }
}

/// Journal attribution only: annotate the enclosing `http_request` span with
/// the observer principal that resolved this route, so per-client polling can
/// be answered from journal records without process forensics. Recording a
/// field the current span does not declare is a no-op, so non-HTTP callers
/// are unaffected.
fn record_observer_principal(principal: &str) {
    tracing::Span::current().record("observer_principal", tracing::field::display(principal));
}

pub(crate) fn observer_visibility_scope_for(
    runtime_id: &str,
    principal: &str,
    entitlement: &str,
    visibility_policy_generation: u64,
) -> String {
    crate::ids::visibility_scope_id(
        runtime_id,
        principal,
        entitlement,
        visibility_policy_generation,
    )
}

pub(crate) fn observer_scope_authority(state: &AppState) -> (&'static str, &'static str) {
    if state.require_control_token {
        (CONTROL_SCOPE_PRINCIPAL, CONTROL_SCOPE_ENTITLEMENT)
    } else {
        (
            crate::runtime_db::observer_sync::PUBLIC_SCOPE_PRINCIPAL,
            crate::runtime_db::observer_sync::PUBLIC_SCOPE_ENTITLEMENT,
        )
    }
}

/// `GET /api/agents/{agent_id}/projection-snapshot`: the per-Agent
/// canonical projection snapshot at one committed consistency boundary.
/// The handler does authorization, the capability gate, hard limits, and
/// serialization only; every anchor comes from one committed database read
/// view assembled by the host, and the boundary equals that view's
/// per-Agent event head. Active Agents are addressable by ID, including
/// subagents outside the roster. Unknown and inactive IDs return the same
/// not-found shape.
pub async fn agent_projection_snapshot(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> AxumResponse {
    let started_at = std::time::Instant::now();
    if let Err(error) = authorize_remote_access(&headers, &state) {
        return authentication_error_response(error).into_response();
    }
    let (principal, entitlement) = match observer_principal_and_entitlement(&headers, &state) {
        Ok(authority) => authority,
        Err(error) => return authentication_error_response(error).into_response(),
    };
    let budget = state.projection_snapshot_limits.timeout;
    let deadline = tokio::time::Instant::now() + budget;
    let verification =
        match super::agents::load_observer_sync_verification_scoped(&state, deadline).await {
            Ok(verification) => verification,
            Err(error) => {
                diagnostics::record_projection_snapshot_failure();
                return projection_gate_error_response(
                    "/agents/{agent_id}/projection-snapshot",
                    error.into(),
                );
            }
        };
    if !advertised_observer_sync_capabilities(&verification)
        .contains(&PROJECTION_SNAPSHOT_CAPABILITY)
    {
        tracing::warn!(
            capability = "agents.projection-snapshot.v1",
            runtime_identity_stable = verification.runtime_identity_stable,
            agent_identity_reserved = verification.agent_identity_reserved,
            projection_snapshot_verified = verification.projection_snapshot_verified,
            "observer-sync capability gate rejected the request; the durable \
             verification for this database is failing (see \
             observer_sync_capability_verifications rows)"
        );
        diagnostics::record_projection_snapshot_failure();
        return http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            HttpErrorEnvelope::new(
                "capability_unavailable",
                "the agents.projection-snapshot.v1 capability is not verified for this database",
            )
            .hint("see the handshake capabilities; route registration alone never serves this contract"),
        )
        .into_response();
    }
    let gate_state = Arc::clone(&state);
    let boundary_agent_id = agent_id.clone();
    let result = state
        .projection_gate
        .run_owned(
            ProjectionKey::AgentProjectionSnapshot(agent_id.clone(), principal.clone()),
            deadline,
            budget,
            move |context| async move {
                context
                    .blocking(move |scope| {
                        let limits = gate_state.projection_snapshot_limits.clone();
                        let host = gate_state.host.clone();
                        let db = host.runtime_db().with_read_scope(scope);
                        let snapshot = host
                            .agent_projection_snapshot_scoped(&boundary_agent_id, &db)
                            .map_err(error_response)
                            .map_err(ProjectionFailure::from)?;
                        let Some(snapshot) = snapshot else {
                            // Unknown and inactive identities share one
                            // not-found shape: no runtime, epoch, or scope facts.
                            return Err(ProjectionFailure::from(http_error(
                                StatusCode::NOT_FOUND,
                                HttpErrorEnvelope::new(
                                    "agent_not_found",
                                    "no accessible Agent for this request",
                                ),
                            )));
                        };
                        let visibility_scope_id = observer_visibility_scope_for(
                            &snapshot.runtime_id,
                            &principal,
                            entitlement,
                            snapshot.visibility_policy_generation,
                        );
                        let snapshot = AgentProjectionSnapshot {
                            contract_version: AGENT_PROJECTION_SNAPSHOT_CONTRACT_VERSION,
                            runtime_id: snapshot.runtime_id,
                            event_log_epoch: snapshot.event_log_epoch,
                            visibility_scope_id,
                            agent_id: snapshot.agent_id,
                            snapshot_through_seq: snapshot.snapshot_through_seq,
                            event_head_seq: snapshot.event_head_seq,
                            oldest_retained_seq: snapshot.oldest_retained_seq,
                            projection: AgentCanonicalProjection {
                                agent: snapshot.agent,
                                relations: snapshot.canonical_relations,
                                current_work_item: snapshot.current_work_item.map(|work_item| {
                                    AgentWorkItemAnchor {
                                        work_item_id: work_item.work_item_id,
                                        state: work_item.state,
                                        plan_status: work_item.plan_status,
                                        revision: work_item.revision,
                                        updated_at: work_item.updated_at,
                                    }
                                }),
                                conversation: ConversationRevisionAnchors {
                                    latest_message_id: snapshot.conversation.latest_message_id,
                                    latest_transcript_entry_id: snapshot
                                        .conversation
                                        .latest_transcript_entry_id,
                                },
                                latest_brief: snapshot.latest_brief.map(|brief| AgentLatestBrief {
                                    brief_id: brief.brief_id,
                                    created_event_seq: brief.created_event_seq,
                                    created_at: brief.created_at,
                                    preview: brief.preview,
                                }),
                                hydration_tombstones: Vec::new(),
                                hydration_references: snapshot
                                    .hydration_references
                                    .into_iter()
                                    .map(|reference| AgentHydrationKey {
                                        record_kind: match reference.record_kind {
                                            crate::host::ObserverSyncRecordKindData::Message => {
                                                ObserverSyncRecordKind::Message
                                            }
                                            crate::host::ObserverSyncRecordKindData::Brief => {
                                                ObserverSyncRecordKind::Brief
                                            }
                                            crate::host::ObserverSyncRecordKindData::TranscriptEntry => {
                                                ObserverSyncRecordKind::TranscriptEntry
                                            }
                                        },
                                        record_id: reference.record_id,
                                    })
                                    .collect(),
                            },
                        };
                        let bytes = crate::host::observer_json_bytes(&snapshot)
                            .map_err(error_response)
                            .map_err(ProjectionFailure::from)?;
                        if bytes.len() > limits.max_serialized_bytes {
                            return Err(ProjectionFailure::from(http_error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        HttpErrorEnvelope::new(
                            "projection_snapshot_too_large",
                            "projection snapshot exceeds the maximum serialized response size",
                        )
                        .extension("serialized_bytes", bytes.len())
                        .extension("max_serialized_bytes", limits.max_serialized_bytes),
                    )));
                        }
                        diagnostics::record_projection_snapshot(started_at.elapsed(), bytes.len());
                        db.check_read_scope()
                            .map_err(error_response)
                            .map_err(ProjectionFailure::from)?;
                        Ok(bytes)
                    })
                    .await?
            },
        )
        .await;
    match result {
        Ok(bytes) => traced_json_bytes("/agents/{agent_id}/projection-snapshot", started_at, bytes),
        Err(ProjectionGateError::StaleServed(bytes)) => traced_json_bytes_with_stale_marker(
            "/agents/{agent_id}/projection-snapshot",
            started_at,
            bytes,
        ),
        Err(error) => {
            diagnostics::record_projection_snapshot_failure();
            projection_gate_error_response("/agents/{agent_id}/projection-snapshot", error)
        }
    }
}

#[cfg(test)]
mod tests;
