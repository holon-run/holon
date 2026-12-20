use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::time::Duration;

use super::{
    http_trace::ProviderHttpTraceRequest, AttemptTokenUsage, ProviderCacheUsage,
    ProviderFallbackDisposition, ProviderStreamReadError, ProviderThrottleHintSource,
    ProviderThrottleKind, ProviderThrottleMetadata, ProviderThrottleReason,
    ProviderTransportDiagnostics, ReqwestTransportDiagnostics,
};
use crate::types::TokenUsage;

pub const TRANSPORT_SOURCE_CHAIN_MAX_ENTRIES: usize = 8;
const TRANSPORT_SOURCE_TEXT_MAX_CHARS: usize = 512;

pub(crate) fn bound_transport_source_chain(
    messages: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    messages
        .into_iter()
        .map(|message| sanitize_transport_source_text(&message))
        .filter(|message| !message.is_empty())
        .filter(|message| seen.insert(message.clone()))
        .take(TRANSPORT_SOURCE_CHAIN_MAX_ENTRIES)
        .collect()
}

fn sanitize_transport_source_text(raw: &str) -> String {
    let trimmed = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if trimmed.is_empty() {
        return String::new();
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("authorization:")
        || lower.contains("bearer ")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("access_token")
        || lower.contains("access-token")
        || lower.contains("x-api-key")
        || lower.contains("capability_secret")
        || lower.contains("/api/callbacks/wake/")
        || lower.contains("/api/callbacks/enqueue/")
        || lower.contains("/callbacks/wake/")
        || lower.contains("/callbacks/enqueue/")
    {
        return "<redacted-sensitive-error-context>".into();
    }

    let public_prefix = trimmed
        .find('{')
        .map(|index| {
            let prefix = trimmed[..index].trim_end_matches([' ', ':']);
            if prefix.is_empty() {
                "<redacted-structured-error-context>".to_string()
            } else {
                format!("{prefix}: <redacted-structured-error-context>")
            }
        })
        .unwrap_or_else(|| trimmed.to_string());
    let sanitized = public_prefix
        .split_whitespace()
        .map(sanitize_transport_error_token)
        .collect::<Vec<_>>()
        .join(" ");
    if sanitized.chars().count() <= TRANSPORT_SOURCE_TEXT_MAX_CHARS {
        return sanitized;
    }
    let mut truncated = sanitized
        .chars()
        .take(TRANSPORT_SOURCE_TEXT_MAX_CHARS.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

fn sanitize_transport_error_token(raw: &str) -> String {
    let start = raw
        .char_indices()
        .find(|(_, ch)| !matches!(ch, '(' | '[' | '{' | '"' | '\''))
        .map(|(index, _)| index)
        .unwrap_or(raw.len());
    let end = raw
        .char_indices()
        .rev()
        .find(|(_, ch)| !matches!(ch, ')' | ']' | '}' | ',' | ';' | '"' | '\''))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(start);
    let (prefix, token, suffix) = (&raw[..start], &raw[start..end], &raw[end..]);
    let sanitized = if let Ok(mut url) = url::Url::parse(token) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        url.to_string()
    } else if std::path::Path::new(token).is_absolute() {
        std::path::Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| format!("<redacted-path>/{name}"))
            .unwrap_or_else(|| "<redacted-path>".into())
    } else {
        token.to_string()
    };
    format!("{prefix}{sanitized}{suffix}")
}

pub const PROVIDER_MAX_RETRIES: usize = 2;
pub const PROVIDER_RATE_LIMIT_MAX_RETRIES: usize = 3;
const PROVIDER_RETRY_BASE_BACKOFF_MS: u64 = 200;
const PROVIDER_SERVER_ERROR_RETRY_BASE_BACKOFF_MS: u64 = 2_000;
const PROVIDER_RETRY_JITTER_MAX_PERCENT: u64 = 25;
pub const PROVIDER_RETRY_SERVER_HINT_CAP_MS: u64 = 30_000;
pub const PROVIDER_RECOVERY_BASE_BACKOFF_MS: u64 = 2_000;
pub const PROVIDER_RECOVERY_MAX_BACKOFF_MS: u64 = 30_000;
pub const PROVIDER_RECOVERY_MAX_FALLBACKS: usize = 2;
const PROVIDER_RETRY_AFTER_MAX_SECONDS: u64 = 35 * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailureKind {
    Timeout,
    Connection,
    CredentialRefreshBusy,
    RateLimited,
    PaymentRequired,
    ServerError,
    EmptyResponse,
    OutputTruncated,
    AuthError,
    ContractError,
    InvalidResponse,
    UnsupportedTransport,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetryDisposition {
    Retryable,
    FailFast,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProviderFailureClassification {
    pub kind: ProviderFailureKind,
    pub disposition: RetryDisposition,
}

#[derive(Debug, Error)]
#[error("{message}")]
pub struct ProviderTransportError {
    pub classification: ProviderFailureClassification,
    pub code: Option<String>,
    pub status: Option<u16>,
    pub retry_after: Option<Duration>,
    pub diagnostics: Option<ProviderTransportDiagnostics>,
    pub token_usage: Option<TokenUsage>,
    /// Raw prompt-cache accounting observed on the failing response, when the
    /// transport parsed a usage block before classifying the failure. Mirrors
    /// `ProviderTurnResponse.cache_usage` on the success path so failed
    /// attempts do not silently drop cache attribution.
    pub cache_usage: Option<ProviderCacheUsage>,
    /// Transport-normalized usage for this attempt (`attempt_token_usage.v1`).
    pub normalized_token_usage: Option<AttemptTokenUsage>,
    /// Bounded, locally-authored evidence about the failure (for example
    /// attachment budget counts). Entries are presentation evidence only:
    /// they never come from provider payloads and never affect retry,
    /// classification, or fallback behavior.
    pub details: BTreeMap<String, String>,
    chat_output_truncation_retry_fits: bool,
    message: String,
}

pub(crate) const CHAT_OUTPUT_TRUNCATION_HINT: &str = "\n\n本轮少发几个工具调用，每个调用必须完整。";

pub(crate) fn allow_chat_output_truncation_retry(error: &mut anyhow::Error) {
    if let Some(error) = error.downcast_mut::<ProviderTransportError>() {
        error.chat_output_truncation_retry_fits = true;
    }
}

pub(crate) fn chat_output_truncation_retry_fits(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ProviderTransportError>()
        .is_some_and(|error| error.chat_output_truncation_retry_fits)
}

pub fn set_provider_transport_streaming(
    mut error: anyhow::Error,
    streaming: bool,
) -> anyhow::Error {
    if let Some(transport_error) = error.downcast_mut::<ProviderTransportError>() {
        if let Some(diagnostics) = transport_error.diagnostics.as_mut() {
            diagnostics.streaming = Some(streaming);
        }
    }
    error
}

pub fn set_provider_transport_response_stream_started(
    mut error: anyhow::Error,
    started: bool,
) -> anyhow::Error {
    if let Some(transport_error) = error.downcast_mut::<ProviderTransportError>() {
        if let Some(diagnostics) = transport_error.diagnostics.as_mut() {
            diagnostics.response_stream_started = Some(started);
        } else if started {
            transport_error.diagnostics = Some(ProviderTransportDiagnostics {
                stage: "streaming_response_body".to_string(),
                streaming: Some(true),
                response_stream_started: Some(true),
                provider: None,
                model_ref: None,
                url: None,
                status: transport_error.status,
                stream_read_error: None,
                stream_body_bytes_received: None,
                stream_chunk_count: None,
                sse_event_count: None,
                reqwest: None,
                context_budget: None,
                http_trace: None,
                quota_identity: None,
                retry_after_not_before: None,
                throttle: None,
                source_chain: Vec::new(),
            });
        }
    }
    error
}

pub fn set_provider_transport_quota_identity(
    mut error: anyhow::Error,
    identity: super::ProviderQuotaIdentity,
) -> anyhow::Error {
    if let Some(transport_error) = error.downcast_mut::<ProviderTransportError>() {
        if let Some(diagnostics) = transport_error.diagnostics.as_mut() {
            diagnostics.quota_identity = Some(identity);
        }
    }
    error
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRetryDelaySource {
    ServerRetryAfter,
    ServerErrorExponentialBackoff,
    ComputedBackoff,
}

impl ProviderRetryDelaySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ServerRetryAfter => "server_retry_after",
            Self::ServerErrorExponentialBackoff => "server_error_exponential_backoff",
            Self::ComputedBackoff => "computed_backoff",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRetryDelay {
    Wait {
        backoff: Duration,
        source: ProviderRetryDelaySource,
    },
    SkipToFallback,
}

impl ProviderFailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Connection => "connection",
            Self::CredentialRefreshBusy => "credential_refresh_busy",
            Self::RateLimited => "rate_limited",
            Self::PaymentRequired => "payment_required",
            Self::ServerError => "server_error",
            Self::EmptyResponse => "empty_response",
            Self::OutputTruncated => "output_truncated",
            Self::AuthError => "auth_error",
            Self::ContractError => "contract_error",
            Self::InvalidResponse => "invalid_response",
            Self::UnsupportedTransport => "unsupported_transport",
            Self::Unknown => "unknown",
        }
    }
}

impl RetryDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retryable => "retryable",
            Self::FailFast => "fail_fast",
        }
    }
}

pub fn provider_fallback_disposition(kind: ProviderFailureKind) -> ProviderFallbackDisposition {
    match kind {
        ProviderFailureKind::Timeout | ProviderFailureKind::Connection => {
            ProviderFallbackDisposition::Deferred
        }
        ProviderFailureKind::RateLimited | ProviderFailureKind::PaymentRequired => {
            ProviderFallbackDisposition::Deferred
        }
        _ => ProviderFallbackDisposition::Immediate,
    }
}

pub fn provider_retry_policy_json() -> Value {
    json!({
        "max_retries_per_provider": PROVIDER_MAX_RETRIES,
        "max_attempts_per_provider": provider_max_attempts(),
        "max_rate_limit_retries": PROVIDER_RATE_LIMIT_MAX_RETRIES,
        "base_backoff_ms": PROVIDER_RETRY_BASE_BACKOFF_MS,
        "server_error_base_backoff_ms": PROVIDER_SERVER_ERROR_RETRY_BASE_BACKOFF_MS,
        "server_error_jitter_max_percent": PROVIDER_RETRY_JITTER_MAX_PERCENT,
        "server_error_backoff_cap_ms": PROVIDER_RETRY_SERVER_HINT_CAP_MS,
        "server_hint_cap_ms": PROVIDER_RETRY_SERVER_HINT_CAP_MS,
        "server_hint_semantics": "429 Retry-After is capped and retried in the current provider turn; 503 hints above the cap skip remaining retries and defer to fallback",
        "retryable_failure_kinds": [
            ProviderFailureKind::Timeout.as_str(),
            ProviderFailureKind::Connection.as_str(),
            ProviderFailureKind::CredentialRefreshBusy.as_str(),
            ProviderFailureKind::RateLimited.as_str(),
            ProviderFailureKind::ServerError.as_str(),
            ProviderFailureKind::EmptyResponse.as_str(),
            ProviderFailureKind::OutputTruncated.as_str(),
        ],
        "fail_fast_failure_kinds": [
            ProviderFailureKind::PaymentRequired.as_str(),
            ProviderFailureKind::AuthError.as_str(),
            ProviderFailureKind::ContractError.as_str(),
            ProviderFailureKind::InvalidResponse.as_str(),
            ProviderFailureKind::UnsupportedTransport.as_str(),
            ProviderFailureKind::Unknown.as_str(),
        ],
        "fallback": {
            "max_lineage_fallbacks": PROVIDER_RECOVERY_MAX_FALLBACKS,
            "deferred_base_backoff_ms": PROVIDER_RECOVERY_BASE_BACKOFF_MS,
            "deferred_max_backoff_ms": PROVIDER_RECOVERY_MAX_BACKOFF_MS,
            "deferred_failure_kinds": [
                ProviderFailureKind::Timeout.as_str(),
                ProviderFailureKind::Connection.as_str(),
            ],
        },
    })
}

pub fn provider_max_attempts() -> usize {
    PROVIDER_MAX_RETRIES + 1
}

pub fn provider_retry_backoff(attempt: usize) -> Duration {
    Duration::from_millis(PROVIDER_RETRY_BASE_BACKOFF_MS * attempt as u64)
}

pub fn provider_retry_jitter_seed(provider_name: &str, model_ref: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in provider_name.bytes().chain([0]).chain(model_ref.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn provider_server_error_retry_backoff(attempt: usize, jitter_seed: u64) -> Duration {
    let exponent = attempt.saturating_sub(1).min(63);
    let exponential = PROVIDER_SERVER_ERROR_RETRY_BASE_BACKOFF_MS
        .saturating_mul(1u64 << exponent)
        .min(PROVIDER_RETRY_SERVER_HINT_CAP_MS);
    let jitter_cap = exponential
        .saturating_mul(PROVIDER_RETRY_JITTER_MAX_PERCENT)
        .checked_div(100)
        .unwrap_or_default()
        .min(PROVIDER_RETRY_SERVER_HINT_CAP_MS.saturating_sub(exponential));
    let jitter = if jitter_cap == 0 {
        0
    } else {
        let mut mixed = jitter_seed ^ (attempt as u64).wrapping_mul(0x9e3779b97f4a7c15);
        mixed ^= mixed >> 30;
        mixed = mixed.wrapping_mul(0xbf58476d1ce4e5b9);
        mixed ^= mixed >> 27;
        mixed = mixed.wrapping_mul(0x94d049bb133111eb);
        mixed ^= mixed >> 31;
        mixed % (jitter_cap + 1)
    };
    Duration::from_millis(exponential.saturating_add(jitter))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderRetryAfter {
    pub observed_at: chrono::DateTime<chrono::Utc>,
    pub not_before: chrono::DateTime<chrono::Utc>,
    pub delay: Duration,
}

impl ProviderRetryAfter {
    #[cfg(any(test, feature = "runtime-tests"))]
    pub fn from_delay(delay: Duration) -> Option<Self> {
        Self::from_delay_at(delay, chrono::Utc::now())
    }

    fn from_delay_at(delay: Duration, observed_at: chrono::DateTime<chrono::Utc>) -> Option<Self> {
        if delay.is_zero() || delay > Duration::from_secs(PROVIDER_RETRY_AFTER_MAX_SECONDS) {
            return None;
        }
        let not_before = observed_at.checked_add_signed(chrono::Duration::from_std(delay).ok()?)?;
        Some(Self {
            observed_at,
            not_before,
            delay,
        })
    }
}

pub fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<ProviderRetryAfter> {
    parse_retry_after_at(headers, chrono::Utc::now())
}

fn parse_retry_after_at(
    headers: &reqwest::header::HeaderMap,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Option<ProviderRetryAfter> {
    let raw = headers
        .get(&reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if raw.is_empty() {
        return None;
    }
    // RFC 9110 delta-seconds: a non-negative integer; zero means no wait is
    // required, so fall back to the computed backoff.
    if raw.bytes().all(|byte| byte.is_ascii_digit()) {
        let seconds = raw.parse::<u64>().ok()?;
        return ProviderRetryAfter::from_delay_at(Duration::from_secs(seconds), observed_at);
    }
    let date = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let delay = date
        .with_timezone(&chrono::Utc)
        .signed_duration_since(observed_at)
        .to_std()
        .ok()?;
    ProviderRetryAfter::from_delay_at(delay, observed_at)
}

pub fn provider_retry_delay(
    attempt: usize,
    kind: ProviderFailureKind,
    retry_after: Option<Duration>,
    jitter_seed: u64,
) -> ProviderRetryDelay {
    let (computed, computed_source) = if kind == ProviderFailureKind::ServerError {
        (
            provider_server_error_retry_backoff(attempt, jitter_seed),
            ProviderRetryDelaySource::ServerErrorExponentialBackoff,
        )
    } else if kind == ProviderFailureKind::RateLimited {
        (
            provider_retry_backoff(attempt)
                .min(Duration::from_millis(PROVIDER_RETRY_SERVER_HINT_CAP_MS)),
            ProviderRetryDelaySource::ComputedBackoff,
        )
    } else {
        (
            provider_retry_backoff(attempt),
            ProviderRetryDelaySource::ComputedBackoff,
        )
    };
    // Retry-After is a server-side throttle hint; only the kinds that carry
    // that semantic (429 rate limits and 5xx server errors) may extend the wait.
    let server_hint = match kind {
        ProviderFailureKind::RateLimited | ProviderFailureKind::ServerError => retry_after,
        _ => None,
    };
    let Some(server_hint) = server_hint else {
        return ProviderRetryDelay::Wait {
            backoff: computed,
            source: computed_source,
        };
    };
    if server_hint > Duration::from_millis(PROVIDER_RETRY_SERVER_HINT_CAP_MS) {
        return ProviderRetryDelay::SkipToFallback;
    }
    ProviderRetryDelay::Wait {
        backoff: server_hint.max(computed),
        source: ProviderRetryDelaySource::ServerRetryAfter,
    }
}

pub fn classify_provider_error(error: &anyhow::Error) -> ProviderFailureClassification {
    error
        .downcast_ref::<ProviderTransportError>()
        .map(|error| error.classification)
        .unwrap_or(ProviderFailureClassification {
            kind: ProviderFailureKind::Unknown,
            disposition: RetryDisposition::FailFast,
        })
}

pub fn provider_error_retry_after(error: &anyhow::Error) -> Option<Duration> {
    error
        .downcast_ref::<ProviderTransportError>()
        .and_then(|error| error.retry_after)
}

pub fn provider_throttle_metadata(
    retry_after: Option<ProviderRetryAfter>,
) -> ProviderThrottleMetadata {
    ProviderThrottleMetadata {
        kind: ProviderThrottleKind::Transient,
        reason: ProviderThrottleReason::RateLimited,
        observed_at: retry_after
            .map(|hint| hint.observed_at)
            .unwrap_or_else(chrono::Utc::now),
        not_before: retry_after.map(|hint| hint.not_before),
        hint_source: retry_after.map(|_| ProviderThrottleHintSource::RetryAfter),
    }
}

fn is_documented_bigmodel_hard_quota(
    provider: Option<&str>,
    model_ref: Option<&str>,
    url: Option<&str>,
    body: &str,
) -> bool {
    let Some(definition) = holon_domain::model_values::provider_definition("bigmodel") else {
        return false;
    };
    let Some(route) =
        model_ref.and_then(|route| crate::config::ModelRouteRef::parse_compatible(route).ok())
    else {
        return false;
    };
    if provider != Some(definition.route_provider)
        || route.provider.as_str() != definition.route_provider
        || route.endpoint.as_str() != definition.route_endpoint
    {
        return false;
    }
    let expected = format!(
        "{}/v1/messages",
        definition.default_base_url.trim_end_matches('/')
    );
    let Some(actual_url) = url.and_then(|url| reqwest::Url::parse(url).ok()) else {
        return false;
    };
    if reqwest::Url::parse(&expected).ok().as_ref() != Some(&actual_url)
        || body.len() > MAX_UPSTREAM_ERROR_BODY_BYTES
    {
        return false;
    }
    // Only the documented error.code envelope is evidence; quota wording
    // and timezone-less reset text do not establish hard quota or a deadline.
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")?
                .get("code")?
                .as_str()
                .map(|code| code == "1310")
        })
        .unwrap_or(false)
}

pub fn provider_transport_error(
    classification: ProviderFailureClassification,
    status: Option<u16>,
    diagnostics: Option<ProviderTransportDiagnostics>,
    message: impl Into<String>,
) -> anyhow::Error {
    provider_transport_error_with_code(classification, None, status, diagnostics, message)
}

pub fn provider_transport_error_with_evidence(
    classification: ProviderFailureClassification,
    code: Option<&str>,
    status: Option<u16>,
    diagnostics: Option<ProviderTransportDiagnostics>,
    token_usage: Option<TokenUsage>,
    retry_after: Option<Duration>,
    message: impl Into<String>,
) -> anyhow::Error {
    ProviderTransportError {
        classification,
        code: code.map(ToString::to_string),
        status,
        diagnostics,
        token_usage,
        cache_usage: None,
        normalized_token_usage: None,
        retry_after,
        details: BTreeMap::new(),
        chat_output_truncation_retry_fits: false,
        message: message.into(),
    }
    .into()
}

/// Attach raw cache accounting and transport-normalized usage to a transport
/// error. Called by transports when the failing response already carried a
/// usage block, so failed attempts keep cache/token attribution instead of
/// collapsing to `None` in the attempt record.
pub fn set_provider_transport_usage_evidence(
    mut error: anyhow::Error,
    cache_usage: Option<ProviderCacheUsage>,
    normalized_token_usage: Option<AttemptTokenUsage>,
) -> anyhow::Error {
    if let Some(transport_error) = error.downcast_mut::<ProviderTransportError>() {
        if cache_usage.is_some() {
            transport_error.cache_usage = cache_usage;
        }
        if normalized_token_usage.is_some() {
            transport_error.normalized_token_usage = normalized_token_usage;
        }
    }
    error
}

pub fn provider_transport_error_with_code(
    classification: ProviderFailureClassification,
    code: Option<&str>,
    status: Option<u16>,
    diagnostics: Option<ProviderTransportDiagnostics>,
    message: impl Into<String>,
) -> anyhow::Error {
    provider_transport_error_with_evidence(
        classification,
        code,
        status,
        diagnostics,
        None,
        None,
        message,
    )
}

/// Attaches bounded, locally-typed evidence to a provider transport error.
///
/// Presentation layers decide which entries are safe and useful to show;
/// attaching evidence does not change classification, retry, or fallback.
pub fn set_provider_transport_details(
    mut error: anyhow::Error,
    details: impl IntoIterator<Item = (String, String)>,
) -> anyhow::Error {
    if let Some(transport_error) = error.downcast_mut::<ProviderTransportError>() {
        transport_error.details.extend(details);
    }
    error
}

pub fn provider_transport_error_with_code_and_retry_after(
    classification: ProviderFailureClassification,
    code: Option<&str>,
    status: Option<u16>,
    diagnostics: Option<ProviderTransportDiagnostics>,
    retry_after: Option<Duration>,
    message: impl Into<String>,
) -> anyhow::Error {
    provider_transport_error_with_evidence(
        classification,
        code,
        status,
        diagnostics,
        None,
        retry_after,
        message,
    )
}

pub fn classify_reqwest_transport_error_with_trace(
    context: &str,
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    error: reqwest::Error,
    trace: Option<&ProviderHttpTraceRequest>,
) -> anyhow::Error {
    let status = error.status().map(|status| status.as_u16());
    let raw_source_chain = error_chain_messages(&error);
    let classification = classify_reqwest_transport_failure(stage, &error, &raw_source_chain);
    let message = format_reqwest_transport_error_message(
        context,
        stage,
        classification.kind == ProviderFailureKind::Timeout,
        error.to_string(),
    );
    let source_chain =
        bound_transport_source_chain(std::iter::once(error.to_string()).chain(raw_source_chain));
    provider_transport_error(
        classification,
        status,
        Some(reqwest_transport_diagnostics(
            stage,
            provider,
            model_ref,
            url,
            &error,
            source_chain,
            trace,
        )),
        message,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn classify_streaming_body_reqwest_error_with_trace(
    context: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    response_status: Option<u16>,
    error: reqwest::Error,
    stream_body_bytes_received: u64,
    stream_chunk_count: u64,
    sse_event_count: u64,
    trace: Option<&ProviderHttpTraceRequest>,
) -> anyhow::Error {
    let stage = "streaming_response_body";
    let error_status = error.status().map(|status| status.as_u16());
    let diag_status = error_status.or(response_status);
    let raw_source_chain = error_chain_messages(&error);
    let classification = classify_reqwest_transport_failure(stage, &error, &raw_source_chain);
    let message = format_reqwest_transport_error_message(
        context,
        stage,
        classification.kind == ProviderFailureKind::Timeout,
        error.to_string(),
    );
    let reqwest_diag = ReqwestTransportDiagnostics {
        is_timeout: error.is_timeout(),
        is_connect: error.is_connect(),
        is_request: error.is_request(),
        is_body: error.is_body(),
        is_decode: error.is_decode(),
        is_redirect: error.is_redirect(),
        status: error_status,
    };
    let source_chain =
        bound_transport_source_chain(std::iter::once(error.to_string()).chain(raw_source_chain));
    if let Some(trace) = trace {
        trace.write_stream_failure(
            stage,
            ProviderStreamReadError::ChunkRead,
            diag_status,
            stream_body_bytes_received,
            stream_chunk_count,
            sse_event_count,
            Some(&reqwest_diag),
            &source_chain,
        );
    }
    let http_trace = trace.and_then(|trace| trace.diagnostics(diag_status));
    provider_transport_error(
        classification,
        error_status,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: Some(true),
            response_stream_started: Some(true),
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url
                .or_else(|| error.url().map(reqwest::Url::as_str))
                .map(sanitize_transport_url),
            status: diag_status,
            stream_read_error: Some(ProviderStreamReadError::ChunkRead),
            stream_body_bytes_received: Some(stream_body_bytes_received),
            stream_chunk_count: Some(stream_chunk_count),
            sse_event_count: Some(sse_event_count),
            reqwest: Some(reqwest_diag),
            context_budget: None,
            http_trace,
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain,
        }),
        message,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn streaming_body_idle_timeout_error_with_trace(
    context: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    response_status: Option<u16>,
    reason: impl Into<String>,
    stream_body_bytes_received: u64,
    stream_chunk_count: u64,
    sse_event_count: u64,
    trace: Option<&ProviderHttpTraceRequest>,
) -> anyhow::Error {
    let stage = "streaming_response_body";
    let source_chain = bound_transport_source_chain([reason.into()]);
    if let Some(trace) = trace {
        trace.write_stream_failure(
            stage,
            ProviderStreamReadError::IdleTimeout,
            response_status,
            stream_body_bytes_received,
            stream_chunk_count,
            sse_event_count,
            None,
            &source_chain,
        );
    }
    let http_trace = trace.and_then(|trace| trace.diagnostics(response_status));
    provider_transport_error(
        ProviderFailureClassification {
            kind: ProviderFailureKind::Timeout,
            disposition: RetryDisposition::Retryable,
        },
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: Some(true),
            response_stream_started: Some(true),
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: response_status,
            stream_read_error: Some(ProviderStreamReadError::IdleTimeout),
            stream_body_bytes_received: Some(stream_body_bytes_received),
            stream_chunk_count: Some(stream_chunk_count),
            sse_event_count: Some(sse_event_count),
            reqwest: None,
            context_budget: None,
            http_trace,
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain,
        }),
        context.to_string(),
    )
}

fn format_reqwest_transport_error_message(
    context: &str,
    stage: &str,
    timed_out: bool,
    raw_error: String,
) -> String {
    if timed_out {
        let body_label = match stage {
            "streaming_response_body" => Some("the streaming response body"),
            "response_body" => Some("the response body"),
            _ => None,
        };
        if let Some(body_label) = body_label {
            return format!("{context}: timed out while reading {body_label}");
        }
    }
    format!("{context}: {raw_error}")
}

fn classify_reqwest_transport_failure(
    stage: &str,
    error: &reqwest::Error,
    source_chain: &[String],
) -> ProviderFailureClassification {
    if error.is_timeout() {
        ProviderFailureClassification {
            kind: ProviderFailureKind::Timeout,
            disposition: RetryDisposition::Retryable,
        }
    } else if error.is_connect() {
        ProviderFailureClassification {
            kind: ProviderFailureKind::Connection,
            disposition: RetryDisposition::Retryable,
        }
    } else if is_retryable_request_send_transport_failure(stage, source_chain)
        || is_retryable_response_body_read_interruption(stage, error, source_chain)
    {
        ProviderFailureClassification {
            kind: ProviderFailureKind::Connection,
            disposition: RetryDisposition::Retryable,
        }
    } else {
        ProviderFailureClassification {
            kind: ProviderFailureKind::Unknown,
            disposition: RetryDisposition::FailFast,
        }
    }
}

fn is_retryable_request_send_transport_failure(stage: &str, source_chain: &[String]) -> bool {
    if !matches!(stage, "request_send" | "streaming_request_send") {
        return false;
    }

    source_chain.iter().any(|message| {
        let message = message.to_ascii_lowercase();
        message.contains("connection error")
            || message.contains("connection closed")
            || message.contains("connection reset")
            || message.contains("connection aborted")
            || message.contains("tls close_notify")
            || message.contains("broken pipe")
    })
}

fn is_retryable_response_body_read_interruption(
    stage: &str,
    error: &reqwest::Error,
    source_chain: &[String],
) -> bool {
    if !matches!(stage, "response_body" | "streaming_response_body") {
        return false;
    }
    if !(error.is_body() || error.is_decode()) {
        return false;
    }

    source_chain.iter().any(|message| {
        let message = message.to_ascii_lowercase();
        message.contains("unexpected eof")
            || message.contains("end of file")
            || message.contains("connection reset")
            || message.contains("connection closed")
            || message.contains("connection aborted")
            || message.contains("broken pipe")
            || message.contains("incomplete message")
            || message.contains("error reading a body from connection")
            || message.contains("chunk size")
            || message.contains("request or response body error")
    })
}

pub fn classify_status_error_with_trace(
    context: &str,
    stage: &str,
    provider: Option<&str>,
    model_ref: Option<&str>,
    url: Option<&str>,
    status: StatusCode,
    body: String,
    trace: Option<&ProviderHttpTraceRequest>,
    retry_after: Option<ProviderRetryAfter>,
) -> anyhow::Error {
    let detail = extract_upstream_error_detail(&body);
    let deterministic_error =
        is_known_deterministic_provider_error(detail.as_ref(), Some(body.as_str()));
    let classification = match status {
        StatusCode::PAYMENT_REQUIRED => ProviderFailureClassification {
            kind: ProviderFailureKind::PaymentRequired,
            disposition: RetryDisposition::FailFast,
        },
        StatusCode::TOO_MANY_REQUESTS => ProviderFailureClassification {
            kind: ProviderFailureKind::RateLimited,
            disposition: RetryDisposition::Retryable,
        },
        StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE
            if is_upstream_auth_error(detail.as_ref()) =>
        {
            ProviderFailureClassification {
                kind: ProviderFailureKind::AuthError,
                disposition: RetryDisposition::FailFast,
            }
        }
        _ if deterministic_error => ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ProviderFailureClassification {
            kind: ProviderFailureKind::AuthError,
            disposition: RetryDisposition::FailFast,
        },
        _ if status.is_server_error() => ProviderFailureClassification {
            kind: ProviderFailureKind::ServerError,
            disposition: RetryDisposition::Retryable,
        },
        _ if status.is_client_error() => ProviderFailureClassification {
            kind: ProviderFailureKind::ContractError,
            disposition: RetryDisposition::FailFast,
        },
        _ => ProviderFailureClassification {
            kind: ProviderFailureKind::Unknown,
            disposition: RetryDisposition::FailFast,
        },
    };
    let code = canonical_context_length_status_code(status, detail.as_ref(), Some(&body))
        .or_else(|| detail.as_ref().and_then(|detail| detail.code.as_deref()))
        .or_else(|| status_error_code(&body));
    let detail_message = detail
        .as_ref()
        .map(format_upstream_error_detail)
        .filter(|detail| !detail.is_empty())
        .map(|detail| format!(": {detail}"))
        .unwrap_or_default();
    let tool_protocol_hint = (status == StatusCode::BAD_REQUEST
        && is_explicit_tool_protocol_rejection(detail.as_ref()))
        .then_some(
            ". This endpoint explicitly rejected the requested tool protocol; update the provider/model/endpoint or builtin_web_search configuration. Holon will not remove the tool or retry with a degraded request.",
        )
        .unwrap_or_default();
    let throttle = (status == StatusCode::TOO_MANY_REQUESTS).then(|| {
        let mut metadata = provider_throttle_metadata(retry_after);
        if is_documented_bigmodel_hard_quota(provider, model_ref, url, &body) {
            metadata.kind = ProviderThrottleKind::HardQuota;
            metadata.reason = ProviderThrottleReason::BigmodelWeeklyMonthlyQuota;
        }
        metadata
    });
    provider_transport_error_with_code_and_retry_after(
        classification,
        code,
        Some(status.as_u16()),
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: None,
            response_stream_started: Some(false),
            provider: provider.map(ToString::to_string),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: Some(status.as_u16()),
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(Some(status.as_u16()))),
            quota_identity: None,
            retry_after_not_before: retry_after.map(|hint| hint.not_before),
            throttle,
            source_chain: status_error_source_chain(provider, status),
        }),
        retry_after.map(|hint| hint.delay),
        format!("{context} with status {status}{detail_message}{tool_protocol_hint}"),
    )
}

fn status_error_code(body: &str) -> Option<&'static str> {
    body.contains("Items are not persisted when `store` is set to false")
        .then_some("non_persisted_item_id")
}

const MAX_UPSTREAM_ERROR_BODY_BYTES: usize = 16 * 1024;
const MAX_UPSTREAM_ERROR_FIELD_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamErrorDetail {
    pub error_type: Option<String>,
    pub code: Option<String>,
    pub message: Option<String>,
}

pub(super) fn is_upstream_auth_error(detail: Option<&UpstreamErrorDetail>) -> bool {
    detail.is_some_and(|detail| {
        [detail.code.as_deref(), detail.error_type.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| {
                matches!(
                    value,
                    "authentication_error" | "invalid_api_key" | "invalid_authentication"
                )
            })
    })
}

fn is_upstream_quota_error(detail: Option<&UpstreamErrorDetail>) -> bool {
    detail.is_some_and(|detail| {
        [detail.code.as_deref(), detail.error_type.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| {
                matches!(
                    value,
                    "insufficient_quota"
                        | "quota_exceeded"
                        | "rate_limit_exceeded"
                        | "billing_hard_limit_reached"
                        | "payment_required"
                )
            })
    })
}

fn strip_quoted_echoes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        let is_quote_opener = ch == '"'
            || (ch == '\''
                && index
                    .checked_sub(1)
                    .is_none_or(|prev| !chars[prev].is_alphanumeric()));
        if is_quote_opener {
            if let Some(rel_end) = chars[index + 1..].iter().position(|&c| c == ch) {
                let end = index + 1 + rel_end;
                out.push(' ');
                index = end + 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

fn normalize_overflow_message(message: &str) -> String {
    let stripped = strip_quoted_echoes(message).replace('`', " ");
    stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn parse_leading_usize(text: &str) -> Option<(usize, &str)> {
    let trimmed = text.trim_start();
    let digit_end = trimmed
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digit_end == 0 {
        return None;
    }
    let value = trimmed[..digit_end].parse::<usize>().ok()?;
    Some((value, &trimmed[digit_end..]))
}

fn matches_maximum_context_length_overflow(normalized: &str) -> bool {
    let Some((_, after_prefix)) = normalized.split_once("maximum context length is ") else {
        return false;
    };
    let Some((limit, after_limit)) = parse_leading_usize(after_prefix) else {
        return false;
    };
    if limit == 0 || !after_limit.trim_start().starts_with("token") {
        return false;
    }
    for marker in [
        "you requested ",
        "messages resulted in ",
        "input resulted in ",
    ] {
        if let Some((_, after_marker)) = after_limit.split_once(marker) {
            if let Some((actual, _)) = parse_leading_usize(after_marker) {
                return actual > limit;
            }
        }
    }
    after_limit.contains("however") && after_limit.contains("please reduce the length of")
}

fn matches_combined_input_output_ceiling_overflow(normalized: &str) -> bool {
    for marker in [
        "inputs tokens + max_new_tokens must be <=",
        "input tokens + max_new_tokens must be <=",
        "inputs tokens + max_tokens must be <=",
        "input tokens + max_tokens must be <=",
    ] {
        if let Some((_, after_marker)) = normalized.split_once(marker) {
            if let Some((limit, _)) = parse_leading_usize(after_marker) {
                if limit > 0 {
                    return true;
                }
            }
        }
    }
    false
}

fn matches_input_length_upper_bound_overflow(normalized: &str) -> bool {
    if let Some((_, after_range)) = normalized.split_once("range of input length should be [") {
        let Some((min_len, after_min)) = parse_leading_usize(after_range) else {
            return false;
        };
        let Some(after_comma) = after_min.trim_start().strip_prefix(',') else {
            return false;
        };
        let Some((max_len, after_max)) = parse_leading_usize(after_comma) else {
            return false;
        };
        let Some(rest) = after_max.trim_start().strip_prefix(']') else {
            return false;
        };
        if max_len == 0 || max_len < min_len {
            return false;
        }
        for actual_marker in [
            "got ",
            "actual is ",
            "actual: ",
            "actual ",
            "current length is ",
            "current is ",
            "input length is ",
            "length is ",
            "received ",
            "was ",
        ] {
            if let Some((_, after_actual)) = rest.split_once(actual_marker) {
                if let Some((actual, _)) = parse_leading_usize(after_actual) {
                    return actual > max_len;
                }
            }
        }
        return [
            "exceeds maximum",
            "exceeds the maximum",
            "exceeds upper",
            "exceeds limit",
            "too long",
        ]
        .iter()
        .any(|marker| rest.contains(marker));
    }

    if let Some((_, after_input_length)) = normalized.split_once("input length ") {
        if let Some((actual, after_actual)) = parse_leading_usize(after_input_length) {
            let after_actual = after_actual.trim_start();
            for cmp in ["exceeds ", "exceeded ", "greater than ", "> "] {
                if let Some(after_cmp) = after_actual.strip_prefix(cmp) {
                    if ["maximum", "max", "limit", "allowed", "window"]
                        .iter()
                        .any(|word| after_cmp.contains(word))
                    {
                        let limit =
                            after_cmp
                                .split(|ch: char| !ch.is_ascii_digit())
                                .find_map(|part| {
                                    (!part.is_empty())
                                        .then(|| part.parse::<usize>().ok())
                                        .flatten()
                                });
                        return limit.is_none_or(|limit| actual > limit);
                    }
                }
            }
        }
    }

    false
}

pub(super) fn is_explicit_input_context_overflow_message(message: &str) -> bool {
    let normalized = normalize_overflow_message(message);
    if normalized.is_empty() {
        return false;
    }
    let direct_match = [
        "context length exceeded",
        "context size exceeded",
        "context window exceeded",
        "context window exceeds limit",
        "context window limit exceeded",
        "exceeds context window",
        "exceeds the context window",
        "exceeds context length",
        "exceeds the context length",
        "exceeds the available context size",
        "exceed the available context size",
        "exceeded the available context size",
        "exceeds the maximum context length",
        "exceeds maximum context length",
        "exceeds model context length",
        "exceeds the model's maximum context length",
        "context window is too small",
        "prompt is too long",
        "input is too long",
        "input length is too long",
        "input length exceeds",
        "input tokens exceed",
        "input tokens exceeded",
        "input exceeds context",
        "input exceeds the context",
        "request exceeds context",
        "request exceeds the context",
    ]
    .iter()
    .any(|marker| normalized.contains(marker));

    direct_match
        || matches_maximum_context_length_overflow(&normalized)
        || matches_combined_input_output_ceiling_overflow(&normalized)
        || matches_input_length_upper_bound_overflow(&normalized)
}

pub(super) fn canonical_context_length_status_code(
    status: StatusCode,
    detail: Option<&UpstreamErrorDetail>,
    raw_text: Option<&str>,
) -> Option<&'static str> {
    // Explicit authentication or account errors take precedence over wording
    // in the upstream message, which might mention the rejected prompt.
    if !matches!(
        status,
        StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE
    ) || is_upstream_auth_error(detail)
        || is_upstream_quota_error(detail)
    {
        return None;
    }

    if detail.is_some_and(|detail| {
        [detail.code.as_deref(), detail.error_type.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| {
                matches!(
                    value,
                    "context_length_exceeded"
                        | "exceed_context_size_error"
                        | "model_context_window_exceeded"
                )
            })
    }) {
        return Some("context_length_exceeded");
    }

    let message = detail
        .and_then(|detail| detail.message.as_deref())
        .or_else(|| {
            // Don't infer overflow from unrelated fields (e.g. echoed input) in a JSON body.
            detail
                .is_none()
                .then(|| raw_text.filter(|text| !text.trim_start().starts_with(['{', '[', '"'])))
                .flatten()
        });
    let explicit_overflow = message.is_some_and(is_explicit_input_context_overflow_message);

    explicit_overflow.then_some("context_length_exceeded")
}

pub fn is_known_deterministic_provider_error(
    detail: Option<&UpstreamErrorDetail>,
    raw_text: Option<&str>,
) -> bool {
    raw_text.is_some_and(is_known_deterministic_provider_error_text)
        || detail.is_some_and(|detail| {
            detail
                .error_type
                .as_deref()
                .is_some_and(is_known_deterministic_provider_error_text)
                || detail
                    .code
                    .as_deref()
                    .is_some_and(is_known_deterministic_provider_error_text)
                || detail
                    .message
                    .as_deref()
                    .is_some_and(is_known_deterministic_provider_error_text)
        })
}

pub fn is_known_deterministic_provider_error_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "no user query found in messages",
        "context_length_exceeded",
        "context length exceeded",
        "maximum context length",
        "context window exceeded",
        "context window is too small",
        "prompt is too long",
        "input is too long",
        "too many tokens",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

pub fn is_explicit_tool_protocol_rejection(detail: Option<&UpstreamErrorDetail>) -> bool {
    detail.is_some_and(|detail| {
        detail
            .code
            .as_deref()
            .is_some_and(|code| matches!(code, "unsupported_tool" | "tool_not_supported"))
    })
}

pub fn extract_upstream_error_detail(body: &str) -> Option<UpstreamErrorDetail> {
    if body.len() > MAX_UPSTREAM_ERROR_BODY_BYTES {
        return None;
    }
    let value = serde_json::from_str::<Value>(body).ok()?;
    extract_upstream_error_detail_from_value(&value)
}

pub fn extract_upstream_error_detail_from_value(value: &Value) -> Option<UpstreamErrorDetail> {
    let object = if let Some(error) = value.get("error") {
        error.as_object()?
    } else {
        value.as_object()?
    };

    let detail = UpstreamErrorDetail {
        error_type: object
            .get("type")
            .and_then(Value::as_str)
            .and_then(sanitize_upstream_error_text),
        code: object
            .get("code")
            .and_then(Value::as_str)
            .and_then(sanitize_upstream_error_text),
        message: object
            .get("message")
            .and_then(Value::as_str)
            .and_then(sanitize_upstream_error_text),
    };
    (detail.error_type.is_some() || detail.code.is_some() || detail.message.is_some())
        .then_some(detail)
}

pub fn format_upstream_error_detail(detail: &UpstreamErrorDetail) -> String {
    let mut fields = Vec::new();
    if let Some(error_type) = detail.error_type.as_deref() {
        fields.push(format!("type={error_type}"));
    }
    if let Some(code) = detail.code.as_deref() {
        fields.push(format!("code={code}"));
    }
    if let Some(message) = detail.message.as_deref() {
        fields.push(format!("message={message}"));
    }
    fields.join(", ")
}

pub fn sanitized_provider_error(error: &anyhow::Error) -> Option<String> {
    // Do not expose private endpoints or bare API keys in tool diagnostics.
    // Reuse the upstream credential redactor and its Unicode-safe size bound.
    let text = error
        .to_string()
        .split_whitespace()
        .map(|token| {
            if token.contains("://")
                || token
                    .split(|ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '_')
                    .any(|part| part.starts_with("sk-"))
            {
                "[REDACTED]"
            } else {
                token
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    sanitize_upstream_error_text(&text)
}

fn sanitize_upstream_error_text(raw: &str) -> Option<String> {
    let mut sanitized = String::new();
    let mut redact_tokens = 0usize;
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let token = if redact_tokens > 0 {
            redact_tokens -= 1;
            if lower == "bearer" {
                redact_tokens = 1;
                token.to_string()
            } else {
                "[REDACTED]".to_string()
            }
        } else if lower == "bearer" {
            redact_tokens = 1;
            token.to_string()
        } else if lower == "authorization:" || lower == "authorization" {
            redact_tokens = 2;
            token.to_string()
        } else if let Some((key, _)) = token.split_once('=') {
            if matches!(
                key.to_ascii_lowercase().as_str(),
                "api_key"
                    | "apikey"
                    | "access_token"
                    | "refresh_token"
                    | "token"
                    | "authorization"
                    | "cookie"
            ) {
                format!("{key}=[REDACTED]")
            } else {
                token.to_string()
            }
        } else if let Some(query_start) = token.find('?') {
            format!("{}?[REDACTED]", &token[..query_start])
        } else {
            token.to_string()
        };
        if !sanitized.is_empty() {
            sanitized.push(' ');
        }
        sanitized.push_str(&token);
    }
    let sanitized = sanitized.trim();
    if sanitized.is_empty() {
        return None;
    }
    let mut bounded = sanitized
        .chars()
        .take(MAX_UPSTREAM_ERROR_FIELD_CHARS)
        .collect::<String>();
    if sanitized.chars().count() > MAX_UPSTREAM_ERROR_FIELD_CHARS {
        bounded.push('…');
    }
    Some(bounded)
}

fn status_error_source_chain(provider: Option<&str>, status: StatusCode) -> Vec<String> {
    if provider == Some("openai-codex")
        && matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return vec![
            "OpenAI Codex uses Codex CLI authentication.".into(),
            "The Codex CLI access token may be expired or revoked.".into(),
            "Run `codex login`, then retry.".into(),
        ];
    }
    Vec::new()
}

pub fn invalid_response_error(context: &str, error: impl std::fmt::Display) -> anyhow::Error {
    provider_transport_error(
        ProviderFailureClassification {
            kind: ProviderFailureKind::InvalidResponse,
            disposition: RetryDisposition::FailFast,
        },
        None,
        None,
        format!("{context}: {error}"),
    )
}

pub fn invalid_response_error_with_trace(
    context: &str,
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    error: impl std::fmt::Display,
    trace: Option<&ProviderHttpTraceRequest>,
) -> anyhow::Error {
    let error = error.to_string();
    provider_transport_error(
        ProviderFailureClassification {
            kind: ProviderFailureKind::InvalidResponse,
            disposition: RetryDisposition::FailFast,
        },
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: None,
            response_stream_started: None,
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: None,
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(None)),
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain: bound_transport_source_chain([error.clone()]),
        }),
        format!("{context}: {error}"),
    )
}

/// #2902: provider returned a structurally invalid but plausibly transient
/// response (e.g. `stop_reason=tool_use` with zero tool-call blocks). Unlike
/// `invalid_response_error_with_trace`, the same provider chain is retried
/// before the failure surfaces.
pub fn retryable_invalid_response_error_with_trace(
    context: &str,
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    error: impl std::fmt::Display,
    trace: Option<&ProviderHttpTraceRequest>,
    token_usage: TokenUsage,
) -> anyhow::Error {
    let error = error.to_string();
    provider_transport_error_with_evidence(
        ProviderFailureClassification {
            kind: ProviderFailureKind::InvalidResponse,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: None,
            response_stream_started: None,
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: None,
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(None)),
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain: bound_transport_source_chain([error.clone()]),
        }),
        Some(token_usage),
        None,
        format!("{context}: {error}"),
    )
}

pub fn empty_response_error(
    context: &str,
    error: impl std::fmt::Display,
    token_usage: TokenUsage,
) -> anyhow::Error {
    provider_transport_error_with_evidence(
        ProviderFailureClassification {
            kind: ProviderFailureKind::EmptyResponse,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        None,
        Some(token_usage),
        None,
        format!("{context}: {error}"),
    )
}

pub fn empty_response_error_with_trace(
    context: &str,
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    error: impl std::fmt::Display,
    trace: Option<&ProviderHttpTraceRequest>,
    token_usage: TokenUsage,
) -> anyhow::Error {
    let error = error.to_string();
    provider_transport_error_with_evidence(
        ProviderFailureClassification {
            kind: ProviderFailureKind::EmptyResponse,
            disposition: RetryDisposition::Retryable,
        },
        None,
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: None,
            response_stream_started: None,
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: None,
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(None)),
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain: bound_transport_source_chain([error.clone()]),
        }),
        Some(token_usage),
        None,
        format!("{context}: {error}"),
    )
}

pub fn timeout_transport_error_with_trace(
    context: &str,
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    reason: impl Into<String>,
    trace: Option<&ProviderHttpTraceRequest>,
) -> anyhow::Error {
    provider_transport_error(
        ProviderFailureClassification {
            kind: ProviderFailureKind::Timeout,
            disposition: RetryDisposition::Retryable,
        },
        None,
        Some(ProviderTransportDiagnostics {
            stage: stage.to_string(),
            streaming: None,
            response_stream_started: None,
            provider: Some(provider.to_string()),
            model_ref: model_ref.map(ToString::to_string),
            url: url.map(sanitize_transport_url),
            status: None,
            stream_read_error: None,
            stream_body_bytes_received: None,
            stream_chunk_count: None,
            sse_event_count: None,
            reqwest: None,
            context_budget: None,
            http_trace: trace.and_then(|trace| trace.diagnostics(None)),
            quota_identity: None,
            retry_after_not_before: None,
            throttle: None,
            source_chain: bound_transport_source_chain([reason.into()]),
        }),
        context.to_string(),
    )
}

pub fn sanitize_transport_url(raw: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw) else {
        return raw.to_string();
    };

    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);

    url.to_string()
}

fn reqwest_transport_diagnostics(
    stage: &str,
    provider: &str,
    model_ref: Option<&str>,
    url: Option<&str>,
    error: &reqwest::Error,
    source_chain: Vec<String>,
    trace: Option<&ProviderHttpTraceRequest>,
) -> ProviderTransportDiagnostics {
    let status = error.status().map(|status| status.as_u16());
    ProviderTransportDiagnostics {
        stage: stage.to_string(),
        streaming: None,
        response_stream_started: None,
        provider: Some(provider.to_string()),
        model_ref: model_ref.map(ToString::to_string),
        url: url
            .or_else(|| error.url().map(reqwest::Url::as_str))
            .map(sanitize_transport_url),
        status,
        stream_read_error: None,
        stream_body_bytes_received: None,
        stream_chunk_count: None,
        sse_event_count: None,
        reqwest: Some(ReqwestTransportDiagnostics {
            is_timeout: error.is_timeout(),
            is_connect: error.is_connect(),
            is_request: error.is_request(),
            is_body: error.is_body(),
            is_decode: error.is_decode(),
            is_redirect: error.is_redirect(),
            status,
        }),
        context_budget: None,
        http_trace: trace.and_then(|trace| trace.diagnostics(status)),
        quota_identity: None,
        retry_after_not_before: None,
        throttle: None,
        source_chain,
    }
}

fn error_chain_messages(error: &reqwest::Error) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = error.source();
    while let Some(source) = current {
        let message = source.to_string();
        if !message.trim().is_empty() {
            chain.push(message);
        }
        current = source.source();
    }
    chain
}

pub fn format_provider_failure(model_ref: &str, attempts: usize, error: &anyhow::Error) -> String {
    let classification = classify_provider_error(error);
    let transport_error = error.downcast_ref::<ProviderTransportError>();
    let status = error
        .downcast_ref::<ProviderTransportError>()
        .and_then(|error| error.status)
        .map(|status| format!(", status={status}"))
        .unwrap_or_default();
    let shared_account_rate_limited = classification.kind == ProviderFailureKind::RateLimited
        && (transport_error.and_then(|error| error.code.as_deref())
            == Some("shared_account_rate_limited")
            || transport_error
                .and_then(|error| error.diagnostics.as_ref())
                .and_then(|diagnostics| diagnostics.quota_identity.as_ref())
                .is_some());
    let kind = if shared_account_rate_limited {
        "shared_account_rate_limited"
    } else {
        classification.kind.as_str()
    };
    match classification.disposition {
        RetryDisposition::Retryable => format!(
            "{model_ref}: retries_exhausted after {attempts} attempts ({kind}{status}): {error}",
        ),
        RetryDisposition::FailFast => format!("{model_ref}: fail_fast ({kind}{status}): {error}",),
    }
}

#[cfg(test)]
mod tests;
