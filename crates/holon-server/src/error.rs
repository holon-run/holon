use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{
        rejection::{BytesRejection, FailedToBufferBody, JsonRejection},
        FromRequest, Request,
    },
    http::StatusCode,
    Json,
};
use holon_domain::{RuntimeErrorContext, RuntimeErrorDescriptor, RuntimeErrorDomain};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpErrorCommitState {
    DefinitelyNotCommitted,
    Committed,
    Unknown,
    NotApplicable,
}

impl HttpErrorCommitState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefinitelyNotCommitted => "definitely_not_committed",
            Self::Committed => "committed",
            Self::Unknown => "unknown",
            Self::NotApplicable => "not_applicable",
        }
    }

    pub fn from_context_str(value: &str) -> Option<Self> {
        match value {
            "definitely_not_committed" => Some(Self::DefinitelyNotCommitted),
            "committed" => Some(Self::Committed),
            "unknown" | "indeterminate" => Some(Self::Unknown),
            "not_applicable" => Some(Self::NotApplicable),
            _ => None,
        }
    }
}

pub fn runtime_error_domain_str(domain: RuntimeErrorDomain) -> &'static str {
    match domain {
        RuntimeErrorDomain::Runtime => "runtime",
        RuntimeErrorDomain::Storage => "storage",
        RuntimeErrorDomain::Policy => "policy",
        RuntimeErrorDomain::Io => "io",
        RuntimeErrorDomain::Conflict => "conflict",
        RuntimeErrorDomain::NotFound => "not_found",
        RuntimeErrorDomain::Validation => "validation",
        RuntimeErrorDomain::Provider => "provider",
        RuntimeErrorDomain::Tool => "tool",
        RuntimeErrorDomain::Task => "task",
        RuntimeErrorDomain::Http => "http",
        RuntimeErrorDomain::Unknown => "unknown",
    }
}

/// Sanitized, bounded metadata attached by upstream error paths so the unified
/// HTTP response layer can emit exactly one structured ERROR per 5xx response
/// without printing raw URIs, bodies, credentials, or unfiltered error chains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpServerErrorMetadata {
    pub stage: String,
    pub category: Option<&'static str>,
    pub domain: RuntimeErrorDomain,
    pub reason_code: String,
    pub retryable: bool,
    pub commit_state: HttpErrorCommitState,
    pub agent_id: Option<String>,
    pub identity_incarnation: Option<u64>,
    pub message_id: Option<String>,
    pub delivery_id: Option<String>,
}

impl HttpServerErrorMetadata {
    pub fn new(
        stage: impl Into<String>,
        domain: RuntimeErrorDomain,
        reason_code: impl Into<String>,
        retryable: bool,
        commit_state: HttpErrorCommitState,
    ) -> Self {
        Self {
            stage: sanitize_safe_log_token(&stage.into()).unwrap_or_else(|| "unknown".into()),
            category: None,
            domain,
            reason_code: sanitize_safe_log_token(&reason_code.into())
                .unwrap_or_else(|| "unclassified_server_error".into()),
            retryable,
            commit_state,
            agent_id: None,
            identity_incarnation: None,
            message_id: None,
            delivery_id: None,
        }
    }

    pub fn with_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = sanitize_safe_log_token(&agent_id.into());
        self
    }

    pub fn with_identity_incarnation(mut self, incarnation: u64) -> Self {
        self.identity_incarnation = Some(incarnation);
        self
    }

    pub fn with_message_id(mut self, message_id: impl Into<String>) -> Self {
        self.message_id = sanitize_safe_log_token(&message_id.into());
        self
    }

    pub fn with_delivery_id(mut self, delivery_id: impl Into<String>) -> Self {
        self.delivery_id = sanitize_safe_log_token(&delivery_id.into());
        self
    }

    pub fn from_envelope(envelope: &HttpErrorEnvelope) -> Self {
        let stage = envelope
            .context
            .get("stage")
            .and_then(|value| sanitize_safe_log_token(value))
            .unwrap_or_else(|| "handler".into());
        let commit_state = envelope
            .context
            .get("commit_state")
            .or_else(|| envelope.context.get("persistence_certainty"))
            .or_else(|| envelope.context.get("certainty"))
            .and_then(|value| HttpErrorCommitState::from_context_str(value))
            .unwrap_or(HttpErrorCommitState::Unknown);
        let agent_id = envelope
            .context
            .get("agent_id")
            .map(String::as_str)
            .or_else(|| envelope.extensions.get("agent_id").and_then(Value::as_str))
            .and_then(sanitize_safe_log_token);
        let identity_incarnation = envelope
            .context
            .get("identity_incarnation")
            .and_then(|value| value.parse::<u64>().ok());
        let message_id = envelope
            .correlation
            .message_id
            .as_deref()
            .or_else(|| envelope.context.get("message_id").map(String::as_str))
            .and_then(sanitize_safe_log_token);
        let delivery_id = envelope
            .context
            .get("delivery_id")
            .map(String::as_str)
            .and_then(sanitize_safe_log_token);
        Self {
            stage,
            category: None,
            domain: envelope.domain.unwrap_or(RuntimeErrorDomain::Unknown),
            reason_code: sanitize_safe_log_token(&envelope.code)
                .unwrap_or_else(|| "unclassified_server_error".into()),
            retryable: envelope.retryable.unwrap_or(false),
            commit_state,
            agent_id,
            identity_incarnation,
            message_id,
            delivery_id,
        }
    }

    pub fn fallback_for_status(status: StatusCode) -> Self {
        let reason_code = match status {
            StatusCode::BAD_GATEWAY => "bad_gateway",
            StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
            StatusCode::GATEWAY_TIMEOUT => "gateway_timeout",
            _ => "unclassified_server_error",
        };
        Self {
            stage: "unknown".into(),
            category: None,
            domain: RuntimeErrorDomain::Unknown,
            reason_code: reason_code.into(),
            retryable: false,
            commit_state: HttpErrorCommitState::Unknown,
            agent_id: None,
            identity_incarnation: None,
            message_id: None,
            delivery_id: None,
        }
    }
}

/// Static, request-isolated metadata for 4xx responses produced by
/// `extract_json` rejections. Every value is a compile-time constant, so the
/// unified response layer can label a rejection without reading the request
/// body, the underlying body error, or the raw URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpRequestBodyRejection {
    /// Public envelope `code`, reused verbatim as the response log
    /// `reason_code` so the two can never diverge.
    pub reason_code: &'static str,
}

impl HttpRequestBodyRejection {
    /// `stage` shared by every `extract_json` rejection.
    pub const STAGE: &'static str = "request_body";

    pub const INVALID_JSON: Self = Self {
        reason_code: "invalid_json",
    };
    pub const MISSING_JSON_CONTENT_TYPE: Self = Self {
        reason_code: "missing_json_content_type",
    };
    pub const REQUEST_BODY_TOO_LARGE: Self = Self {
        reason_code: "request_body_too_large",
    };
    pub const REQUEST_BODY_READ_FAILED: Self = Self {
        reason_code: "request_body_read_failed",
    };
    pub const REQUEST_BODY_REJECTED: Self = Self {
        reason_code: "request_body_rejected",
    };
}

fn sanitize_safe_log_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    if trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// Per-request handoff space shared by `http_error`, `extract_json` rejections,
/// and the unified response layer. Each request owns its own slot, so metadata
/// recorded for one request can never label another.
#[derive(Debug, Default)]
pub(crate) struct HttpErrorMetadataSlot {
    pub(crate) server_error: Option<HttpServerErrorMetadata>,
    pub(crate) request_body_rejection: Option<HttpRequestBodyRejection>,
}

tokio::task_local! {
    static HTTP_ERROR_METADATA_SLOT: Arc<Mutex<HttpErrorMetadataSlot>>;
}

pub(crate) async fn scope_http_error_metadata<F, T>(
    slot: Arc<Mutex<HttpErrorMetadataSlot>>,
    future: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    HTTP_ERROR_METADATA_SLOT.scope(slot, future).await
}

/// Record sanitized 5xx error metadata for the active HTTP request so the
/// unified response layer logs it once without upstream duplicate ERROR logs.
pub fn record_http_error_metadata(metadata: HttpServerErrorMetadata) {
    let _ = HTTP_ERROR_METADATA_SLOT.try_with(|slot| {
        if let Ok(mut guard) = slot.lock() {
            guard.server_error = Some(metadata);
        }
    });
}

/// Record the static classification of an `extract_json` rejection for the
/// active HTTP request. Only a 4xx response handed back through the unified
/// response layer picks it up.
fn record_http_request_body_rejection(rejection: HttpRequestBodyRejection) {
    let _ = HTTP_ERROR_METADATA_SLOT.try_with(|slot| {
        if let Ok(mut guard) = slot.lock() {
            guard.request_body_rejection = Some(rejection);
        }
    });
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct HttpErrorEnvelope {
    ok: bool,
    error: String,
    code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    domain: Option<RuntimeErrorDomain>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    context: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "RuntimeErrorContext::is_empty")]
    correlation: Box<RuntimeErrorContext>,
    #[serde(flatten)]
    extensions: Map<String, Value>,
}

impl HttpErrorEnvelope {
    pub fn new(code: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: error.into(),
            code: code.into(),
            hint: None,
            domain: None,
            retryable: None,
            context: BTreeMap::new(),
            correlation: Box::default(),
            extensions: Map::new(),
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = Some(retryable);
        self
    }

    pub fn context(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.context.insert(key.into(), value.into());
        self
    }

    pub fn extension(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extensions.insert(key.into(), value.into());
        self
    }

    pub fn domain(mut self, domain: RuntimeErrorDomain) -> Self {
        self.domain = Some(domain);
        self
    }

    pub fn from_descriptor(descriptor: RuntimeErrorDescriptor) -> Self {
        let mut envelope = Self::new(descriptor.code, descriptor.operator_message);
        envelope.hint = descriptor.recovery_hint;
        envelope.domain = Some(descriptor.domain);
        envelope.retryable = Some(descriptor.retryable);
        envelope.correlation.message_id = descriptor.safe_context.get("message_id").cloned();
        envelope.correlation.turn_id = descriptor.safe_context.get("turn_id").cloned();
        envelope.correlation.run_id = descriptor.safe_context.get("run_id").cloned();
        envelope.correlation.work_item_id = descriptor.safe_context.get("work_item_id").cloned();
        envelope.correlation.tool_execution_id =
            descriptor.safe_context.get("tool_execution_id").cloned();
        envelope.correlation.task_id = descriptor.safe_context.get("task_id").cloned();
        envelope.correlation.provider = descriptor.safe_context.get("provider").cloned();
        envelope.correlation.model_ref = descriptor.safe_context.get("model_ref").cloned();
        envelope.context = descriptor.safe_context;
        envelope
    }
}

pub async fn extract_json<T, S>(request: Request, state: &S) -> Result<T, (StatusCode, Json<Value>)>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    Json::<T>::from_request(request, state)
        .await
        .map(|Json(value)| value)
        .map_err(json_rejection_response)
}

fn json_rejection_response(rejection: JsonRejection) -> (StatusCode, Json<Value>) {
    let status = rejection.status();
    let detail = rejection.to_string();
    // Classify by rejection type only. The status stays whatever Axum produced;
    // status, elapsed time, and error text are never used to infer the reason.
    // `retryable` is stated only for deterministic rejections: a failed body
    // read and unknown rejections omit it because the outcome is unknown, and
    // an omitted value is not permission to resend.
    let (body_rejection, error, include_detail, retryable) = match rejection {
        JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => (
            HttpRequestBodyRejection::INVALID_JSON,
            "request body must be valid JSON matching the expected shape",
            true,
            Some(false),
        ),
        JsonRejection::MissingJsonContentType(_) => (
            HttpRequestBodyRejection::MISSING_JSON_CONTENT_TYPE,
            "request must use Content-Type: application/json",
            false,
            Some(false),
        ),
        JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        )) => (
            HttpRequestBodyRejection::REQUEST_BODY_TOO_LARGE,
            "request body exceeds the size limit",
            false,
            Some(false),
        ),
        JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::UnknownBodyError(_),
        )) => (
            HttpRequestBodyRejection::REQUEST_BODY_READ_FAILED,
            "request body could not be read",
            false,
            None,
        ),
        _ => (
            HttpRequestBodyRejection::REQUEST_BODY_REJECTED,
            "request body was rejected",
            false,
            None,
        ),
    };
    let mut envelope = HttpErrorEnvelope::new(body_rejection.reason_code, error);
    envelope.retryable = retryable;
    if include_detail {
        envelope.context.insert("detail".to_owned(), detail);
    }
    record_http_request_body_rejection(body_rejection);
    http_error(status, envelope)
}

pub fn runtime_error_status(descriptor: &RuntimeErrorDescriptor) -> StatusCode {
    if descriptor.code == "runtime_db_quarantined" {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    match descriptor.domain {
        RuntimeErrorDomain::Validation => StatusCode::BAD_REQUEST,
        RuntimeErrorDomain::NotFound => StatusCode::NOT_FOUND,
        RuntimeErrorDomain::Conflict => StatusCode::CONFLICT,
        RuntimeErrorDomain::Policy => StatusCode::FORBIDDEN,
        RuntimeErrorDomain::Provider => {
            if descriptor.retryable {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::BAD_GATEWAY
            }
        }
        RuntimeErrorDomain::Runtime if descriptor.retryable => StatusCode::SERVICE_UNAVAILABLE,
        RuntimeErrorDomain::Storage | RuntimeErrorDomain::Io if descriptor.retryable => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub fn http_error(status: StatusCode, envelope: HttpErrorEnvelope) -> (StatusCode, Json<Value>) {
    if status.is_server_error() {
        record_http_error_metadata(HttpServerErrorMetadata::from_envelope(&envelope));
    }
    let value = serde_json::to_value(envelope).expect("HTTP error envelope serializes");
    (status, Json(value))
}

pub fn forbidden(reason: impl Into<String>) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::FORBIDDEN,
        HttpErrorEnvelope::new("forbidden", reason),
    )
}

pub fn bad_request(reason: impl Into<String>) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::BAD_REQUEST,
        HttpErrorEnvelope::new("bad_request", reason),
    )
}

pub fn service_unavailable(reason: impl Into<String>) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::SERVICE_UNAVAILABLE,
        HttpErrorEnvelope::new("service_unavailable", reason),
    )
}

pub fn not_found(reason: impl Into<String>) -> (StatusCode, Json<Value>) {
    http_error(
        StatusCode::NOT_FOUND,
        HttpErrorEnvelope::new("not_found", reason),
    )
}

#[cfg(test)]
mod tests;
