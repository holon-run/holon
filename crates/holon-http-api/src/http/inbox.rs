use super::{
    agent_access_error, authentication_error_response, authorize_control, bad_request,
    control::declared_control_caller, error_response, http_error, not_found, ApiJson, AppState,
    HttpErrorEnvelope, PublicAgentError,
};
use axum::{
    body::Body,
    extract::{rejection::QueryRejection, FromRequest, Path, Query, State},
    http::{header, HeaderMap, Request, StatusCode},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::Utc;
use holon_domain::{ids::validate_agent_id_format, AgentRegistryStatus};
pub use holon_inbox::{AgentStatus as InboxAgentStatus, ReadPage as InboxReadPage};
use holon_inbox::{EntryDetail, InboxEntry, InboxError, ReadQuery};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

type HttpResult<T> = Result<T, (StatusCode, Json<Value>)>;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxReadQuery {
    /// Exclusive cursor. Defaults to zero on GET, or the acknowledged position with read_next.
    after_position: Option<u64>,
    binding_id: Option<String>,
    group_key: Option<String>,
    group_by_key: bool,
    include_acked: bool,
    limit: Option<u64>,
}

impl InboxReadQuery {
    fn ledger_query(&self, ack_through: Option<u64>) -> ReadQuery<'_> {
        ReadQuery {
            after_position: self.after_position.or(ack_through).unwrap_or_default(),
            binding_id: self.binding_id.as_deref(),
            group_key: self.group_key.as_deref(),
            group_by_key: self.group_by_key,
            include_acked: self.include_acked,
            limit: self.limit,
            ack_through,
        }
    }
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
            let media_type = payload
                .content_type
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let json = (media_type == "application/json" || media_type.ends_with("+json"))
                .then(|| serde_json::from_slice(&payload.bytes).ok())
                .flatten();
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
            metadata: entry.metadata,
            payload,
        }
    }
}

fn authorize(headers: &HeaderMap, state: &AppState, target: &str) -> HttpResult<()> {
    authorize_control(headers, state).map_err(authentication_error_response)?;
    if let Some(caller) = declared_control_caller(headers)? {
        validate_agent_id_format(caller)
            .map_err(|_| bad_request("x-holon-caller-agent-id is not a valid agent id"))?;
        if caller != target {
            return Err(http_error(
                StatusCode::FORBIDDEN,
                HttpErrorEnvelope::new(
                    "agent_scope_denied",
                    "agent callers may only access their own inbox",
                )
                .extension("caller_agent_id", caller),
            ));
        }
    }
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
        Some(InboxError::Invalid(reason)) if *reason == "inbox page limit out of range" => {
            bad_request(*reason)
        }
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
) -> HttpResult<Json<InboxReadPage>> {
    authorize(&headers, &state, &agent_id)?;
    let Query(query) = query.map_err(|_| bad_request("invalid inbox read query"))?;
    state
        .host
        .with_inbox(move |store| {
            store.read_entries(&agent_id, query.ledger_query(None), Utc::now())
        })
        .await
        .map(Json)
        .map_err(ledger_error)
}

pub(super) async fn entry_detail(
    State(state): State<Arc<AppState>>,
    Path((agent_id, entry_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResult<(
    [(header::HeaderName, &'static str); 1],
    Json<InboxEntryDetail>,
)> {
    authorize(&headers, &state, &agent_id)?;
    let detail = state
        .host
        .with_inbox(move |store| store.read_entry_detail(&agent_id, &entry_id))
        .await
        .map_err(ledger_error)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(detail.into())))
}

pub(super) async fn ack(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    request: Request<Body>,
) -> HttpResult<Json<InboxAckResponse>> {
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
}
