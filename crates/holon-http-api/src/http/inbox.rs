use super::{
    agent_access_error, authentication_error_response, authorize_control, bad_request,
    control::{authorize_external_trigger_target, declared_control_caller},
    error_response, forbidden, http_error, not_found, ApiJson, AppState, HttpErrorEnvelope,
    HttpJsonRejection, PublicAgentError,
};
use axum::{
    body::{Body, Bytes},
    extract::{rejection::QueryRejection, FromRequest, Path, Query, State},
    http::{header, HeaderMap, Request, StatusCode},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use holon_domain::{ids::capability_id, AgentRegistryStatus};
pub use holon_inbox::{
    AgentStatus as InboxAgentStatus, BusinessKeyPage as InboxBusinessKeyPage,
    ContextWindow as InboxContextWindow, ReadPage as InboxReadPage,
};
use holon_inbox::{
    BindingScope, BusinessKey, EntryDetail, InboxEntry, InboxError, IncomingEvent, IncomingPayload,
    ReadQuery, Receipt, WakeClass, DEFAULT_CONTEXT_LIMIT,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_stream::StreamExt;

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

/// Handlers that extract a JSON body: a body rejection keeps its response log
/// label, any other `(StatusCode, Json<Value>)` error converts without one.
type JsonBodyResult<T> = Result<T, HttpJsonRejection>;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxReadQuery {
    /// Exclusive cursor. Defaults to retained_floor_position when omitted on GET, or through_position when omitted in read_next; an explicit cursor below retained_floor_position returns 409 gap_detected.
    after_position: Option<u64>,
    binding_id: Option<String>,
    group_key: Option<String>,
    group_by_key: bool,
    include_acked: bool,
    include_payload: bool,
    limit: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InboxReadRequest {
    ack: bool,
    #[serde(flatten)]
    query: InboxReadQuery,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxDetailRequest {
    ack: bool,
}

impl InboxReadQuery {
    fn ledger_query(&self, ack_through: Option<u64>) -> ReadQuery<'_> {
        ReadQuery {
            after_position: self.after_position.or(ack_through),
            binding_id: self.binding_id.as_deref(),
            group_key: self.group_key.as_deref(),
            group_by_key: self.group_by_key,
            include_acked: self.include_acked,
            include_payload: self.include_payload,
            ack: false,
            limit: self.limit,
            ack_through,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InboxContextQuery {
    position: u64,
    before: Option<u64>,
    after: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum InboxAckRequest {
    Ids(InboxAckIds),
    Prefix(InboxAckPrefix),
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxAckIds {
    entry_ids: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxAckPrefix {
    through_position: u64,
    read_next: Option<InboxReadQuery>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxAckResponse {
    ok: bool,
    agent_id: String,
    acked_count: usize,
    page: Option<InboxReadPage>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxEntryDetail {
    acked_count: usize,
    metadata: InboxEntry,
    payload: Option<InboxDetailPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct InboxDetailPayload {
    content_type: String,
    payload_sha256: String,
    payload_size: u64,
    #[serde(flatten)]
    data: InboxPayloadData,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum InboxPayloadData {
    PayloadJson(Value),
    PayloadText(String),
    PayloadBase64(String),
}

impl From<EntryDetail> for InboxEntryDetail {
    fn from(entry: EntryDetail) -> Self {
        let payload = entry.payload.map(|payload| {
            let json = holon_inbox::InboxPayload::parse_json(&payload.content_type, &payload.bytes);
            let data = match json {
                Some(value) => InboxPayloadData::PayloadJson(value),
                None => match String::from_utf8(payload.bytes) {
                    Ok(text) => InboxPayloadData::PayloadText(text),
                    Err(error) => {
                        InboxPayloadData::PayloadBase64(STANDARD.encode(error.as_bytes()))
                    }
                },
            };
            InboxDetailPayload {
                content_type: payload.content_type,
                payload_sha256: payload.payload_sha256,
                payload_size: entry.metadata.payload_size,
                data,
            }
        });
        Self {
            acked_count: entry.acked_count,
            metadata: entry.metadata,
            payload,
        }
    }
}

pub(super) fn authorize_inbox_target(
    headers: &HeaderMap,
    state: &AppState,
    target: &str,
) -> HttpResult<()> {
    authorize(headers, state, target)
}

fn authorize(headers: &HeaderMap, state: &AppState, target: &str) -> HttpResult<()> {
    authorize_control(headers, state).map_err(authentication_error_response)?;
    declared_control_caller(headers)?;
    // Consult the identity cache only; inbox access must not start an agent or
    // borrow its mutation owner. Incarnation cleanup precedes live intake in B3.
    let access_error = match state
        .host
        .agent_identity_record(target)
        .map_err(error_response)?
        .map(|record| record.status)
    {
        Some(AgentRegistryStatus::Active) => return Ok(()),
        Some(AgentRegistryStatus::Deleting) => PublicAgentError::Deleting {
            agent_id: target.into(),
        },
        Some(AgentRegistryStatus::Deleted) => PublicAgentError::Deleted {
            agent_id: target.into(),
        },
        None => PublicAgentError::NotFound {
            agent_id: target.into(),
        },
    };
    Err(agent_access_error(access_error))
}

fn ledger_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    match error.downcast_ref::<InboxError>() {
        Some(InboxError::EntryNotFound) => not_found("inbox entry not found"),
        Some(InboxError::Invalid(
            reason @ ("inbox page limit out of range"
            | "invalid inbox business key"
            | "inbox context limit out of range"),
        )) => bad_request(*reason),
        Some(InboxError::GapDetected {
            retained_floor_position,
        }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new("gap_detected", "inbox cursor is below the retained floor")
                .extension("retained_floor_position", *retained_floor_position),
        ),
        Some(InboxError::PositionBeyondHead { head_position }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "position_beyond_head",
                "inbox ACK exceeds the head position",
            )
            .extension("head_position", *head_position),
        ),
        _ => error_response(error),
    }
}

pub(super) async fn status(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<InboxAgentStatus>> {
    authorize(&headers, &state, &agent_id)?;
    state
        .host
        .with_inbox(move |store| store.agent_status(&agent_id))
        .await
        .map(Json)
        .map_err(ledger_error)
}

pub(super) async fn entries(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<InboxReadQuery>, QueryRejection>,
) -> HttpResult<NoStore<InboxReadPage>> {
    authorize(&headers, &state, &agent_id)?;
    let Query(query) = query.map_err(|_| bad_request("invalid inbox read query"))?;
    read_page(&state, agent_id, query, false).await
}

type NoStore<T> = ([(header::HeaderName, &'static str); 1], Json<T>);

pub(super) async fn read_entries(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> JsonBodyResult<NoStore<InboxReadPage>> {
    authorize(request.headers(), &state, &agent_id)?;
    let ApiJson(body) = ApiJson::<InboxReadRequest>::from_request(request, &state).await?;
    Ok(read_page(&state, agent_id, body.query, body.ack).await?)
}

async fn read_page(
    state: &AppState,
    agent_id: String,
    query: InboxReadQuery,
    ack: bool,
) -> HttpResult<NoStore<InboxReadPage>> {
    state
        .host
        .with_inbox(move |store| {
            store.read_entries(
                &agent_id,
                ReadQuery {
                    ack,
                    ..query.ledger_query(None)
                },
                Utc::now(),
            )
        })
        .await
        .map(|page| ([(header::CACHE_CONTROL, "no-store")], Json(page)))
        .map_err(ledger_error)
}

pub(super) async fn context(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<InboxContextQuery>, QueryRejection>,
) -> HttpResult<(
    [(header::HeaderName, &'static str); 1],
    Json<InboxContextWindow>,
)> {
    authorize(&headers, &state, &agent_id)?;
    let Query(query) = query.map_err(|_| bad_request("invalid inbox context query"))?;
    let window = state
        .host
        .with_inbox(move |store| {
            store.read_context(
                &agent_id,
                query.position,
                query.before.unwrap_or(DEFAULT_CONTEXT_LIMIT),
                query.after.unwrap_or(DEFAULT_CONTEXT_LIMIT),
            )
        })
        .await
        .map_err(ledger_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(window)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InboxBusinessKeyQuery {
    entity_key: Option<String>,
    operation_key: Option<String>,
    after_position: Option<u64>,
    limit: Option<u64>,
}

pub(super) async fn lookup(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<InboxBusinessKeyQuery>, QueryRejection>,
) -> HttpResult<Json<InboxBusinessKeyPage>> {
    authorize(&headers, &state, &agent_id)?;
    let Query(query) = query.map_err(|_| bad_request("invalid inbox business key query"))?;
    let (key, is_entity) = match (query.entity_key, query.operation_key) {
        (Some(key), None) => (key, true),
        (None, Some(key)) => (key, false),
        _ => return Err(bad_request("supply exactly one inbox business key")),
    };
    state
        .host
        .with_inbox(move |store| {
            let key = if is_entity {
                BusinessKey::Entity(&key)
            } else {
                BusinessKey::Operation(&key)
            };
            store.lookup_business_key(&agent_id, key, query.after_position, query.limit)
        })
        .await
        .map(Json)
        .map_err(ledger_error)
}

pub(super) async fn entry_detail(
    State(state): State<Arc<AppState>>,
    Path((agent_id, entry_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResult<NoStore<InboxEntryDetail>> {
    authorize(&headers, &state, &agent_id)?;
    read_detail(&state, agent_id, entry_id, false).await
}

pub(super) async fn read_entry(
    State(state): State<Arc<AppState>>,
    Path((agent_id, entry_id)): Path<(String, String)>,
    request: Request<Body>,
) -> JsonBodyResult<NoStore<InboxEntryDetail>> {
    authorize(request.headers(), &state, &agent_id)?;
    let ApiJson(body) = ApiJson::<InboxDetailRequest>::from_request(request, &state).await?;
    Ok(read_detail(&state, agent_id, entry_id, body.ack).await?)
}

async fn read_detail(
    state: &AppState,
    agent_id: String,
    entry_id: String,
    ack: bool,
) -> HttpResult<NoStore<InboxEntryDetail>> {
    let detail = state
        .host
        .with_inbox(move |store| {
            if ack {
                store.read_and_ack_entry(&agent_id, &entry_id, Utc::now())
            } else {
                store.read_entry_detail(&agent_id, &entry_id)
            }
        })
        .await
        .map_err(ledger_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(detail.into())))
}

pub(super) async fn ack(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> JsonBodyResult<Json<InboxAckResponse>> {
    authorize(request.headers(), &state, &agent_id)?;
    let ApiJson(request) = ApiJson::<InboxAckRequest>::from_request(request, &state).await?;
    state
        .host
        .with_inbox(move |store| {
            let now = Utc::now();
            let (acked_count, page) = match request {
                InboxAckRequest::Ids(ids) => {
                    let ids = ids.entry_ids.iter().map(String::as_str).collect::<Vec<_>>();
                    (store.ack_ids(&agent_id, &ids, now)?, None)
                }
                InboxAckRequest::Prefix(prefix) => match prefix.read_next {
                    Some(query) => {
                        let (count, page) = store.read_entries_with_ack_count(
                            &agent_id,
                            query.ledger_query(Some(prefix.through_position)),
                            now,
                        )?;
                        (count, Some(page))
                    }
                    None => (
                        store.ack_through(&agent_id, prefix.through_position, now)?,
                        None,
                    ),
                },
            };
            Ok(InboxAckResponse {
                ok: true,
                agent_id,
                acked_count,
                page,
            })
        })
        .await
        .map(Json)
        .map_err(ledger_error)
        .map_err(HttpJsonRejection::from)
}

// ── Dedicated inbox webhook ingress (B3) ───────────────────────────────────

const WEBHOOK_DEFAULT_NAME: &str = "default";

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// First nonempty value in priority order.
fn first_header<'a>(headers: &'a HeaderMap, names: &[&'a str]) -> Option<&'a str> {
    names.iter().find_map(|name| header_value(headers, name))
}

fn payload_too_large() -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        HttpErrorEnvelope::new("payload_too_large", "inbox payload limit exceeded"),
    )
}

async fn read_webhook_body(body: Body, limit: u64) -> HttpResult<Bytes> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| bad_request("failed to read inbox webhook body"))?;
        if chunk.len() as u64 > limit - bytes.len() as u64 {
            return Err(payload_too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(bytes))
}

fn webhook_ingress_error(error: anyhow::Error) -> (StatusCode, Json<Value>) {
    match error.downcast_ref::<InboxError>() {
        Some(InboxError::ExternalIdConflict { first }) => http_error(
            StatusCode::CONFLICT,
            HttpErrorEnvelope::new(
                "external_event_id_conflict",
                "external event ID payload conflict",
            )
            .retryable(false)
            .extension("entry_id", first.entry_id.as_str())
            .extension("position", first.position),
        ),
        Some(InboxError::Backpressure(backpressure)) => match backpressure {
            holon_inbox::Backpressure::PayloadBytes => payload_too_large(),
            holon_inbox::Backpressure::UnreadCount | holon_inbox::Backpressure::UnreadBytes => {
                http_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    HttpErrorEnvelope::new("inbox_backpressure", "inbox unread limits exceeded"),
                )
            }
        },
        Some(InboxError::Invalid(reason)) => bad_request(*reason),
        Some(
            InboxError::BindingInactive(_)
            | InboxError::StaleGeneration { .. }
            | InboxError::BindingNotFound,
        ) => forbidden("invalid webhook token"),
        _ => error_response(error),
    }
}

/// Public capability-token webhook ingress. Resolves the token in the inbox
/// ledger, validates the target agent with read-only registry state (the
/// inbound thread never cold-activates a runtime nor takes the runtime DB
/// write lock), then commits the event and pokes the wake bridge.
pub(super) async fn webhook_ingress(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    let (resolved, limit) = state
        .host
        .with_inbox(move |store| {
            Ok((
                store.resolve_active_webhook_by_token(&token)?,
                store.max_payload_bytes(),
            ))
        })
        .await
        .map_err(error_response)?;
    let resolved = resolved.ok_or_else(|| forbidden("invalid webhook token"))?;
    ingest_webhook_delivery(
        &state,
        &headers,
        body,
        limit,
        resolved.binding.spec.owner_agent_id,
        resolved.webhook_name,
        resolved.binding.spec.binding_id,
        resolved.binding.generation,
        resolved.binding.spec.quiet_window_ms,
        None,
    )
    .await
}

const LEGACY_CALLBACK_WEBHOOK_NAME: &str = "legacy-callback";

fn legacy_callback_binding_id(owner: &str) -> String {
    format!("legacy-callback:{owner}")
}

fn legacy_callback_binding_spec(owner: &str) -> holon_inbox::BindingSpec {
    holon_inbox::BindingSpec {
        binding_id: legacy_callback_binding_id(owner),
        owner_agent_id: owner.to_string(),
        kind: holon_inbox::BindingKind::ExternalTrigger,
        notify_policy: holon_inbox::NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        status: holon_inbox::BindingStatus::Active,
        config: json!({}),
    }
}

/// Deprecated compatibility alias (`POST /api/callbacks/wake/{callback_token}`)
/// that routes through the Event Inbox ledger and `inbox_wake_bridge`.
///
/// Resolves `inbox.db` webhook tokens first; if not found, falls back to active
/// legacy `external_triggers` in `runtime.sqlite` and ingests into an isolated,
/// create-if-absent `external_trigger` compatibility binding
/// (`legacy-callback:{owner}`) in `inbox.db`.
pub async fn callback_wake_alias_ingress(
    Path(token): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<
    (
        StatusCode,
        [(axum::http::header::HeaderName, &'static str); 1],
        Json<Value>,
    ),
    (StatusCode, Json<Value>),
> {
    let lookup_token = token.clone();
    let (resolved, limit) = state
        .host
        .with_inbox(move |store| {
            Ok((
                store.resolve_active_webhook_by_token(&lookup_token)?,
                store.max_payload_bytes(),
            ))
        })
        .await
        .map_err(error_response)?;

    let (status, json) = if let Some(resolved) = resolved {
        ingest_webhook_delivery(
            &state,
            &headers,
            body,
            limit,
            resolved.binding.spec.owner_agent_id,
            resolved.webhook_name,
            resolved.binding.spec.binding_id,
            resolved.binding.generation,
            resolved.binding.spec.quiet_window_ms,
            Some(json!({ "legacy_callback_alias": true })),
        )
        .await?
    } else {
        let (locator, captured_incarnation) = state
            .host
            .resolve_external_trigger_locator(&token)
            .map_err(error_response)?
            .ok_or_else(|| forbidden("invalid callback token"))?;
        if locator.delivery_mode != crate::types::CallbackDeliveryMode::WakeHint {
            return Err(forbidden("callback delivery mode mismatch"));
        }
        let owner = locator.target_agent_id.clone();
        let external_trigger_id = locator.external_trigger_id.clone();
        drop(locator);

        // Fast-path validation before reading the request body.
        validate_webhook_target_agent(&state.host, &owner)?;
        let parsed = parse_webhook_delivery_headers(&headers)?;
        let body = read_webhook_body(body, limit).await?;
        let payload = build_webhook_payload(parsed.content_type, body);
        let summary = format!(
            "webhook {LEGACY_CALLBACK_WEBHOOK_NAME} event {}",
            parsed.external_event_id.as_deref().unwrap_or("(no id)")
        );

        let host = state.host.clone();
        let (binding_id, receipt) = state
            .host
            .with_inbox(
                move |store| -> holon_inbox::Result<HttpResult<(String, Receipt)>> {
                    // Revalidate the legacy callback token, captured agent incarnation,
                    // and read-only agent status after reading the bounded body so a
                    // token revoked or rotated during upload cannot commit or wake.
                    let rechecked = match host.resolve_external_trigger_locator(&token) {
                        Ok(Some(found)) => found,
                        Ok(None) => return Ok(Err(forbidden("invalid callback token"))),
                        Err(err) => return Ok(Err(error_response(err))),
                    };
                    let (rechecked_locator, current_incarnation) = rechecked;
                    if rechecked_locator.delivery_mode
                        != crate::types::CallbackDeliveryMode::WakeHint
                    {
                        return Ok(Err(forbidden("callback delivery mode mismatch")));
                    }
                    if current_incarnation != captured_incarnation
                        || rechecked_locator.target_agent_id != owner
                        || rechecked_locator.external_trigger_id != external_trigger_id
                    {
                        return Ok(Err(forbidden("invalid callback token")));
                    }
                    if let Err(err) = validate_webhook_target_agent(&host, &owner) {
                        return Ok(Err(err));
                    }

                    let now = Utc::now();
                    let binding = store
                        .ensure_binding_if_absent(&legacy_callback_binding_spec(&owner), now)?;
                    let wake_class = parsed.explicit_wake_class.unwrap_or_else(|| {
                        if binding.spec.quiet_window_ms > 0 {
                            WakeClass::Windowed
                        } else {
                            WakeClass::Immediate
                        }
                    });
                    let provenance = json!({
                        "source": "webhook",
                        "webhook_name": LEGACY_CALLBACK_WEBHOOK_NAME,
                        "binding_generation": binding.generation,
                        "legacy_callback_alias": true,
                        "external_trigger_id": external_trigger_id,
                    });
                    let event = IncomingEvent {
                        external_event_id: parsed.external_event_id.as_deref(),
                        business_keys: Default::default(),
                        source: "webhook",
                        event_name: parsed.event_name.as_str(),
                        subject: parsed.subject.as_deref(),
                        group_key: parsed.group_key.as_deref(),
                        wake_class,
                        summary: summary.as_str(),
                        provenance: &provenance,
                        occurred_at: now,
                        payload: payload.as_ref().map(|payload| IncomingPayload {
                            content_type: payload.0.as_str(),
                            bytes: payload.1.as_ref(),
                        }),
                    };
                    let receipt = store.ingest(
                        BindingScope {
                            owner_agent_id: owner.as_str(),
                            binding_id: binding.spec.binding_id.as_str(),
                            generation: binding.generation,
                        },
                        event,
                        now,
                    )?;
                    Ok(Ok((binding.spec.binding_id, receipt)))
                },
            )
            .await
            .map_err(webhook_ingress_error)??;

        finish_webhook_ingress_response(&state, binding_id, receipt)
    };

    Ok((
        status,
        [(
            axum::http::header::HeaderName::from_static("deprecation"),
            "true",
        )],
        json,
    ))
}

struct ParsedWebhookHeaders {
    external_event_id: Option<String>,
    event_name: String,
    group_key: Option<String>,
    subject: Option<String>,
    explicit_wake_class: Option<WakeClass>,
    content_type: Option<String>,
}

fn parse_webhook_delivery_headers(headers: &HeaderMap) -> HttpResult<ParsedWebhookHeaders> {
    let external_event_id = first_header(
        headers,
        &[
            "idempotency-key",
            "webhook-id",
            "x-github-delivery",
            "x-request-id",
        ],
    )
    .map(str::to_string);
    let event_name = first_header(headers, &["x-holon-event", "x-github-event"])
        .unwrap_or("webhook")
        .to_string();
    let group_key = header_value(headers, "x-holon-group-key").map(str::to_string);
    let subject = header_value(headers, "x-holon-subject").map(str::to_string);
    let explicit_wake_class = match header_value(headers, "x-holon-wake-class") {
        None => None,
        Some("immediate") => Some(WakeClass::Immediate),
        Some("windowed") => Some(WakeClass::Windowed),
        Some("record_only") => Some(WakeClass::RecordOnly),
        Some(_) => {
            return Err(bad_request(
                "x-holon-wake-class must be immediate, windowed, or record_only",
            ))
        }
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    Ok(ParsedWebhookHeaders {
        external_event_id,
        event_name,
        group_key,
        subject,
        explicit_wake_class,
        content_type,
    })
}

fn build_webhook_payload(content_type: Option<String>, body: Bytes) -> Option<(String, Bytes)> {
    if body.is_empty() {
        None
    } else {
        Some((
            content_type.unwrap_or_else(|| "application/octet-stream".into()),
            body,
        ))
    }
}

fn finish_webhook_ingress_response(
    state: &AppState,
    binding_id: String,
    receipt: Receipt,
) -> (StatusCode, Json<Value>) {
    let (disposition, entry) = match receipt {
        Receipt::Filtered => ("filtered", None),
        Receipt::Inserted(entry) => ("inserted", Some(entry)),
        Receipt::Duplicate(entry) => ("duplicate", Some(entry)),
        Receipt::CoalescedPing(entry) => ("coalesced_ping", Some(entry)),
    };
    let mut response = json!({
        "ok": true,
        "binding_id": binding_id,
        "disposition": disposition,
    });
    if let Some(entry) = entry {
        // The bridge checks the committed wake gate; the response stays commit-only.
        state.host.notify_inbox_wake();
        response["entry_id"] = json!(entry.entry_id);
        response["position"] = json!(entry.position);
    }
    (StatusCode::ACCEPTED, Json(response))
}

fn validate_webhook_target_agent(
    host: &holon_runtime::host::RuntimeHost,
    owner: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    // Read-only identity check: no runtime activation, no write lock.
    let status = host
        .agent_identity_record(owner)
        .map_err(error_response)?
        .map(|record| record.status);
    match status {
        Some(AgentRegistryStatus::Active) => Ok(()),
        Some(AgentRegistryStatus::Deleting) => {
            Err(agent_access_error(PublicAgentError::Deleting {
                agent_id: owner.to_string(),
            }))
        }
        Some(AgentRegistryStatus::Deleted) => Err(agent_access_error(PublicAgentError::Deleted {
            agent_id: owner.to_string(),
        })),
        None => Err(forbidden("invalid webhook token")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn ingest_webhook_delivery(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Body,
    limit: u64,
    owner: String,
    webhook_name: String,
    binding_id: String,
    generation: u64,
    quiet_window_ms: u64,
    extra_provenance: Option<Value>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    validate_webhook_target_agent(&state.host, &owner)?;
    let parsed = parse_webhook_delivery_headers(headers)?;
    let body = read_webhook_body(body, limit).await?;
    let wake_class = parsed.explicit_wake_class.unwrap_or_else(|| {
        if quiet_window_ms > 0 {
            WakeClass::Windowed
        } else {
            WakeClass::Immediate
        }
    });
    let payload = build_webhook_payload(parsed.content_type, body);
    let summary = format!(
        "webhook {webhook_name} event {}",
        parsed.external_event_id.as_deref().unwrap_or("(no id)")
    );
    let mut provenance = json!({
        "source": "webhook",
        "webhook_name": webhook_name,
        "binding_generation": generation,
    });
    if let (Some(target), Some(extra)) = (
        provenance.as_object_mut(),
        extra_provenance.as_ref().and_then(Value::as_object),
    ) {
        for (k, v) in extra {
            target.insert(k.clone(), v.clone());
        }
    }
    let scope_owner = owner;
    let scope_binding_id = binding_id.clone();
    let host = state.host.clone();
    let receipt = state
        .host
        .with_inbox(move |store| -> holon_inbox::Result<HttpResult<Receipt>> {
            if let Err(err) = validate_webhook_target_agent(&host, &scope_owner) {
                return Ok(Err(err));
            }
            let now = Utc::now();
            let event = IncomingEvent {
                external_event_id: parsed.external_event_id.as_deref(),
                business_keys: Default::default(),
                source: "webhook",
                event_name: parsed.event_name.as_str(),
                subject: parsed.subject.as_deref(),
                group_key: parsed.group_key.as_deref(),
                wake_class,
                summary: summary.as_str(),
                provenance: &provenance,
                occurred_at: now,
                payload: payload.as_ref().map(|payload| IncomingPayload {
                    content_type: payload.0.as_str(),
                    bytes: payload.1.as_ref(),
                }),
            };
            let receipt = store.ingest(
                BindingScope {
                    owner_agent_id: scope_owner.as_str(),
                    binding_id: scope_binding_id.as_str(),
                    generation,
                },
                event,
                now,
            )?;
            Ok(Ok(receipt))
        })
        .await
        .map_err(webhook_ingress_error)??;
    Ok(finish_webhook_ingress_response(state, binding_id, receipt))
}

// ── Inbox webhook control-plane endpoints (B3) ─────────────────────────────

async fn authorize_webhook_control(
    headers: &HeaderMap,
    state: &AppState,
    target: &str,
) -> HttpResult<()> {
    authorize(headers, state, target)?;
    authorize_external_trigger_target(headers, state, target).await
}

fn webhook_url(callback_base_url: &str, token: &str) -> String {
    format!("{callback_base_url}/api/inbox/webhooks/{token}")
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxWebhookListResponse {
    ok: bool,
    agent_id: String,
    items: Vec<InboxWebhookMetadata>,
    callback_base_url_is_loopback: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxWebhookMetadata {
    binding_id: String,
    webhook_name: String,
    status: holon_inbox::BindingStatus,
    generation: u64,
    notify_policy: holon_inbox::NotifyPolicy,
    quiet_window_ms: u64,
    max_hold_ms: u64,
    token_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    filters: Option<holon_inbox::BindingFilters>,
    gap_detected: bool,
    last_error: Option<String>,
    callback_base_url_is_loopback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<chrono::DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<chrono::DateTime<Utc>>,
}

pub(super) async fn webhooks_list(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
) -> HttpResult<Json<InboxWebhookListResponse>> {
    authorize_webhook_control(&headers, &state, &agent_id).await?;
    let items = state
        .host
        .with_inbox({
            let agent_id = agent_id.clone();
            move |store| store.list_webhook_bindings(&agent_id)
        })
        .await
        .map_err(ledger_error)?;
    let callback_base_url_is_loopback =
        crate::callbacks::callback_base_url_is_loopback(&state.host.config().callback_base_url);
    Ok(Json(InboxWebhookListResponse {
        ok: true,
        agent_id,
        items: items
            .into_iter()
            .map(|summary| InboxWebhookMetadata {
                binding_id: summary.binding_id,
                webhook_name: summary.webhook_name,
                status: summary.status,
                generation: summary.generation,
                notify_policy: summary.notify_policy,
                quiet_window_ms: summary.quiet_window_ms,
                max_hold_ms: summary.max_hold_ms,
                token_fingerprint: summary.token_fingerprint,
                filters: summary.filters,
                gap_detected: summary.gap_detected,
                last_error: summary.last_error,
                callback_base_url_is_loopback,
                created_at: Some(summary.created_at),
                updated_at: Some(summary.updated_at),
            })
            .collect(),
        callback_base_url_is_loopback,
    }))
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxWebhookEnsureRequest {
    name: Option<String>,
    policy: Option<holon_inbox::NotifyPolicy>,
    quiet_window_ms: Option<u64>,
    max_hold_ms: Option<u64>,
    filters: Option<holon_inbox::BindingFilters>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxWebhookEnsureResponse {
    ok: bool,
    agent_id: String,
    binding_id: String,
    webhook_name: String,
    webhook_url: String,
    status: holon_inbox::BindingStatus,
    generation: u64,
    token_fingerprint: String,
    rotated: bool,
}

fn fingerprint(token: &str) -> String {
    token
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase()
}

pub(super) async fn webhooks_ensure(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> JsonBodyResult<(
    [(header::HeaderName, &'static str); 1],
    Json<InboxWebhookEnsureResponse>,
)> {
    authorize_webhook_control(request.headers(), &state, &agent_id).await?;
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| bad_request("inbox webhook request body could not be read"))?;
    let request = if body.is_empty() {
        InboxWebhookEnsureRequest::default()
    } else {
        let ApiJson(request) = ApiJson::<InboxWebhookEnsureRequest>::from_request(
            Request::from_parts(parts, Body::from(body)),
            &state,
        )
        .await?;
        request
    };
    let name = request.name.unwrap_or_else(|| WEBHOOK_DEFAULT_NAME.into());
    let options = holon_inbox::WebhookOptions {
        notify_policy: request
            .policy
            .unwrap_or(holon_inbox::NotifyPolicy::Coalesced),
        quiet_window_ms: request.quiet_window_ms.unwrap_or(0),
        max_hold_ms: request.max_hold_ms.unwrap_or(0),
        filters: request.filters,
    };
    let ensure_agent_id = agent_id.clone();
    let outcome = state
        .host
        .with_inbox(move |store| {
            store.ensure_webhook_binding(
                &ensure_agent_id,
                &name,
                options,
                || capability_id("iwh"),
                Utc::now(),
            )
        })
        .await
        .map_err(ledger_error)?;
    let callback_base_url = state.host.config().callback_base_url.clone();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(InboxWebhookEnsureResponse {
            ok: true,
            agent_id,
            binding_id: outcome.binding.spec.binding_id,
            webhook_name: outcome.webhook_name,
            webhook_url: webhook_url(&callback_base_url, &outcome.token),
            status: outcome.binding.spec.status,
            generation: outcome.binding.generation,
            token_fingerprint: fingerprint(&outcome.token),
            rotated: outcome.rotated,
        }),
    ))
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxWebhookRotateRequest {
    name: Option<String>,
}

pub(super) async fn webhooks_rotate(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> JsonBodyResult<(
    [(header::HeaderName, &'static str); 1],
    Json<InboxWebhookEnsureResponse>,
)> {
    authorize_webhook_control(request.headers(), &state, &agent_id).await?;
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| bad_request("inbox webhook request body could not be read"))?;
    let request = if body.is_empty() {
        InboxWebhookRotateRequest::default()
    } else {
        let ApiJson(request) = ApiJson::<InboxWebhookRotateRequest>::from_request(
            Request::from_parts(parts, Body::from(body)),
            &state,
        )
        .await?;
        request
    };
    let name = request.name.unwrap_or_else(|| WEBHOOK_DEFAULT_NAME.into());
    let new_token = capability_id("iwh");
    let rotate_agent_id = agent_id.clone();
    let not_found_name = name.clone();
    let outcome = state
        .host
        .with_inbox(move |store| {
            store.rotate_webhook_binding(&rotate_agent_id, &name, &new_token, Utc::now())
        })
        .await;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return match error.downcast_ref::<InboxError>() {
                Some(InboxError::BindingNotFound) => {
                    Err(not_found(format!("inbox webhook {not_found_name} not found")).into())
                }
                _ => Err(ledger_error(error).into()),
            }
        }
    };
    let callback_base_url = state.host.config().callback_base_url.clone();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(InboxWebhookEnsureResponse {
            ok: true,
            agent_id,
            binding_id: outcome.binding.spec.binding_id,
            webhook_name: outcome.webhook_name,
            webhook_url: webhook_url(&callback_base_url, &outcome.token),
            status: outcome.binding.spec.status,
            generation: outcome.binding.generation,
            token_fingerprint: fingerprint(&outcome.token),
            rotated: true,
        }),
    ))
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxWebhookRevokeRequest {
    name: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct InboxWebhookRevokeResponse {
    ok: bool,
    agent_id: String,
    binding_id: String,
    webhook_name: String,
    status: holon_inbox::BindingStatus,
    generation: u64,
}

pub(super) async fn webhooks_revoke(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> JsonBodyResult<Json<InboxWebhookRevokeResponse>> {
    authorize_webhook_control(request.headers(), &state, &agent_id).await?;
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| bad_request("inbox webhook request body could not be read"))?;
    let request = if body.is_empty() {
        InboxWebhookRevokeRequest::default()
    } else {
        let ApiJson(request) = ApiJson::<InboxWebhookRevokeRequest>::from_request(
            Request::from_parts(parts, Body::from(body)),
            &state,
        )
        .await?;
        request
    };
    let name = request.name.unwrap_or_else(|| WEBHOOK_DEFAULT_NAME.into());
    let revoke_agent_id = agent_id.clone();
    let not_found_name = name.clone();
    let revoked = state
        .host
        .with_inbox(move |store| store.revoke_webhook_binding(&revoke_agent_id, &name, Utc::now()))
        .await;
    let binding = match revoked {
        Ok(binding) => binding,
        Err(error) => {
            return match error.downcast_ref::<InboxError>() {
                Some(InboxError::BindingNotFound) => {
                    Err(not_found(format!("inbox webhook {not_found_name} not found")).into())
                }
                _ => Err(ledger_error(error).into()),
            }
        }
    };
    Ok(Json(InboxWebhookRevokeResponse {
        ok: true,
        agent_id,
        binding_id: binding.spec.binding_id,
        webhook_name: not_found_name.clone(),
        status: binding.spec.status,
        generation: binding.generation,
    }))
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
