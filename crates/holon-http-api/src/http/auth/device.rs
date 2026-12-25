use std::collections::{HashMap, VecDeque};

use axum::http::header::{CACHE_CONTROL, ORIGIN, REFERER};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use super::super::*;

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ23456789";
const USER_CODE_LEN: usize = 8;
const MAX_CONFIRMATION_TOKENS_PER_TX: usize = 8;
const MAX_CLIENT_LABEL_CHARS: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct DeviceLoginPolicy {
    pub max_active_transactions: usize,
    pub transaction_ttl: Duration,
    pub poll_interval: Duration,
    pub slow_down_step: Duration,
    pub max_poll_interval: Duration,
    pub creation_window: Duration,
    pub max_creations_per_window: usize,
    pub lookup_window: Duration,
    pub max_lookups_per_user_window: usize,
    pub max_global_invalid_lookups_per_window: usize,
}

impl Default for DeviceLoginPolicy {
    fn default() -> Self {
        Self {
            max_active_transactions: 64,
            transaction_ttl: Duration::minutes(10),
            poll_interval: Duration::seconds(5),
            slow_down_step: Duration::seconds(5),
            max_poll_interval: Duration::seconds(30),
            creation_window: Duration::minutes(1),
            max_creations_per_window: 30,
            lookup_window: Duration::minutes(1),
            max_lookups_per_user_window: 10,
            max_global_invalid_lookups_per_window: 60,
        }
    }
}

#[derive(Debug, Clone)]
enum DeviceTransactionState {
    Pending,
    Approved { user_id: String },
    Denied,
    Cancelled,
    Consumed,
}

#[derive(Debug, Clone)]
struct ConfirmationBinding {
    session_digest: String,
    issued_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct DeviceTransaction {
    user_code_digest: Option<String>,
    client_label: String,
    expires_at: DateTime<Utc>,
    last_polled_at: Option<DateTime<Utc>>,
    min_poll_interval: Duration,
    state: DeviceTransactionState,
    // Maps confirmation_token_digest -> browser session binding.
    confirmations: HashMap<String, ConfirmationBinding>,
}

pub(crate) struct DeviceLoginStore {
    policy: DeviceLoginPolicy,
    // Keyed ONLY by SHA-256 digest of the private high-entropy device_code.
    transactions: HashMap<String, DeviceTransaction>,
    // Maps SHA-256 digest of normalized user_code -> device_code_digest while Pending.
    user_code_index: HashMap<String, String>,
    creation_timestamps: VecDeque<DateTime<Utc>>,
    user_lookup_timestamps: HashMap<String, VecDeque<DateTime<Utc>>>,
    global_invalid_lookup_timestamps: VecDeque<DateTime<Utc>>,
}

impl Default for DeviceLoginStore {
    fn default() -> Self {
        Self::with_policy(DeviceLoginPolicy::default())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartedDeviceTransaction {
    pub user_code: String,
    pub device_code: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LookedUpDeviceTransaction {
    pub confirmation_token: String,
    pub client_label: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DevicePollOutcome {
    Pending { interval: u64 },
    SlowDown { interval: u64 },
    Claimed { user_id: String },
    Denied,
    Expired,
    Cancelled,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeviceStoreError {
    RateLimited(&'static str),
    InvalidOrExpired,
}

impl DeviceLoginStore {
    pub(crate) fn with_policy(policy: DeviceLoginPolicy) -> Self {
        Self {
            policy,
            transactions: HashMap::new(),
            user_code_index: HashMap::new(),
            creation_timestamps: VecDeque::new(),
            user_lookup_timestamps: HashMap::new(),
            global_invalid_lookup_timestamps: VecDeque::new(),
        }
    }

    fn purge_expired(&mut self, now: DateTime<Utc>) {
        self.transactions.retain(|_, tx| tx.expires_at > now);
        self.user_code_index
            .retain(|_, device_digest| self.transactions.contains_key(device_digest));

        let creation_cutoff = now - self.policy.creation_window;
        while self
            .creation_timestamps
            .front()
            .is_some_and(|ts| *ts <= creation_cutoff)
        {
            self.creation_timestamps.pop_front();
        }

        let lookup_cutoff = now - self.policy.lookup_window;
        while self
            .global_invalid_lookup_timestamps
            .front()
            .is_some_and(|ts| *ts <= lookup_cutoff)
        {
            self.global_invalid_lookup_timestamps.pop_front();
        }
        self.user_lookup_timestamps.retain(|_, queue| {
            while queue.front().is_some_and(|ts| *ts <= lookup_cutoff) {
                queue.pop_front();
            }
            !queue.is_empty()
        });
    }

    pub(crate) fn start(
        &mut self,
        client_name: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<StartedDeviceTransaction, DeviceStoreError> {
        self.purge_expired(now);
        if self.creation_timestamps.len() >= self.policy.max_creations_per_window
            || self.transactions.len() >= self.policy.max_active_transactions
        {
            return Err(DeviceStoreError::RateLimited(
                "too many active or recent device login requests; try again later",
            ));
        }

        let device_code = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let device_digest = crate::authentication::digest_secret(&device_code);

        // Generate a collision-free user code.
        let mut user_code = generate_user_code();
        let mut user_code_digest =
            crate::authentication::digest_secret(&normalize_user_code(&user_code));
        for _ in 0..8 {
            if !self.user_code_index.contains_key(&user_code_digest) {
                break;
            }
            user_code = generate_user_code();
            user_code_digest =
                crate::authentication::digest_secret(&normalize_user_code(&user_code));
        }
        if self.user_code_index.contains_key(&user_code_digest) {
            return Err(DeviceStoreError::RateLimited(
                "device login capacity temporarily exhausted",
            ));
        }

        let expires_at = now + self.policy.transaction_ttl;
        let client_label = sanitize_client_label(client_name);
        self.user_code_index
            .insert(user_code_digest.clone(), device_digest.clone());
        self.transactions.insert(
            device_digest,
            DeviceTransaction {
                user_code_digest: Some(user_code_digest),
                client_label,
                expires_at,
                last_polled_at: None,
                min_poll_interval: self.policy.poll_interval,
                state: DeviceTransactionState::Pending,
                confirmations: HashMap::new(),
            },
        );
        self.creation_timestamps.push_back(now);

        Ok(StartedDeviceTransaction {
            user_code,
            device_code,
            expires_in: self.policy.transaction_ttl.num_seconds().max(1) as u64,
            interval: self.policy.poll_interval.num_seconds().max(1) as u64,
        })
    }

    fn record_user_lookup_attempt(
        &mut self,
        user_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), DeviceStoreError> {
        self.purge_expired(now);
        if self.global_invalid_lookup_timestamps.len()
            >= self.policy.max_global_invalid_lookups_per_window
        {
            return Err(DeviceStoreError::RateLimited(
                "too many verification attempts; try again later",
            ));
        }
        let queue = self
            .user_lookup_timestamps
            .entry(user_id.to_string())
            .or_default();
        if queue.len() >= self.policy.max_lookups_per_user_window {
            return Err(DeviceStoreError::RateLimited(
                "too many verification attempts; try again later",
            ));
        }
        queue.push_back(now);
        Ok(())
    }

    pub(crate) fn lookup_for_browser(
        &mut self,
        raw_user_code: &str,
        user_id: &str,
        session_digest: &str,
        now: DateTime<Utc>,
    ) -> Result<LookedUpDeviceTransaction, DeviceStoreError> {
        self.record_user_lookup_attempt(user_id, now)?;
        let normalized = normalize_user_code(raw_user_code);
        if normalized.len() != USER_CODE_LEN {
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        }
        let code_digest = crate::authentication::digest_secret(&normalized);
        let Some(device_digest) = self.user_code_index.get(&code_digest).cloned() else {
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        };
        let Some(tx) = self.transactions.get_mut(&device_digest) else {
            self.user_code_index.remove(&code_digest);
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        };
        if tx.expires_at <= now || !matches!(tx.state, DeviceTransactionState::Pending) {
            self.user_code_index.remove(&code_digest);
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        }

        if tx.confirmations.len() >= MAX_CONFIRMATION_TOKENS_PER_TX {
            if let Some(oldest_key) = tx
                .confirmations
                .iter()
                .min_by_key(|(_, binding)| binding.issued_at)
                .map(|(key, _)| key.clone())
            {
                tx.confirmations.remove(&oldest_key);
            }
        }
        let confirmation_token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let token_digest = crate::authentication::digest_secret(&confirmation_token);
        tx.confirmations.insert(
            token_digest,
            ConfirmationBinding {
                session_digest: session_digest.to_string(),
                issued_at: now,
            },
        );
        Ok(LookedUpDeviceTransaction {
            confirmation_token,
            client_label: tx.client_label.clone(),
            expires_at: tx.expires_at,
        })
    }

    pub(crate) fn decide_for_browser(
        &mut self,
        raw_user_code: &str,
        confirmation_token: &str,
        decision: DeviceLoginDecision,
        user_id: &str,
        session_digest: &str,
        now: DateTime<Utc>,
    ) -> Result<&'static str, DeviceStoreError> {
        self.record_user_lookup_attempt(user_id, now)?;
        let normalized = normalize_user_code(raw_user_code);
        if normalized.len() != USER_CODE_LEN || confirmation_token.trim().is_empty() {
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        }
        let code_digest = crate::authentication::digest_secret(&normalized);
        let Some(device_digest) = self.user_code_index.get(&code_digest).cloned() else {
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        };
        let Some(tx) = self.transactions.get_mut(&device_digest) else {
            self.user_code_index.remove(&code_digest);
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        };
        if tx.expires_at <= now || !matches!(tx.state, DeviceTransactionState::Pending) {
            self.user_code_index.remove(&code_digest);
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        }

        let token_digest = crate::authentication::digest_secret(confirmation_token);
        let valid_confirmation = tx
            .confirmations
            .get(&token_digest)
            .is_some_and(|binding| binding.session_digest == session_digest);
        if !valid_confirmation {
            self.global_invalid_lookup_timestamps.push_back(now);
            return Err(DeviceStoreError::InvalidOrExpired);
        }

        // Single atomic transition from Pending -> Approved or Denied.
        tx.confirmations.clear();
        tx.user_code_digest = None;
        self.user_code_index.remove(&code_digest);
        let status = match decision {
            DeviceLoginDecision::Approve => {
                tx.state = DeviceTransactionState::Approved {
                    user_id: user_id.to_string(),
                };
                "approved"
            }
            DeviceLoginDecision::Deny => {
                tx.state = DeviceTransactionState::Denied;
                "denied"
            }
        };
        Ok(status)
    }

    pub(crate) fn poll(&mut self, device_code: &str, now: DateTime<Utc>) -> DevicePollOutcome {
        if device_code.len() != 64 || !device_code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return DevicePollOutcome::Invalid;
        }
        let device_digest = crate::authentication::digest_secret(device_code);
        let Some(tx) = self.transactions.get_mut(&device_digest) else {
            self.purge_expired(now);
            return DevicePollOutcome::Invalid;
        };

        // Check expiration first for both pending and approved-unclaimed transactions.
        if tx.expires_at <= now {
            if let Some(code_digest) = tx.user_code_digest.take() {
                self.user_code_index.remove(&code_digest);
            }
            let was_terminal = matches!(
                tx.state,
                DeviceTransactionState::Consumed | DeviceTransactionState::Cancelled
            );
            self.transactions.remove(&device_digest);
            self.purge_expired(now);
            return if was_terminal {
                DevicePollOutcome::Invalid
            } else {
                DevicePollOutcome::Expired
            };
        }

        // Terminal states terminate polling immediately.
        match &tx.state {
            DeviceTransactionState::Denied => {
                self.transactions.remove(&device_digest);
                return DevicePollOutcome::Denied;
            }
            DeviceTransactionState::Cancelled => {
                self.transactions.remove(&device_digest);
                return DevicePollOutcome::Cancelled;
            }
            DeviceTransactionState::Consumed => {
                return DevicePollOutcome::Invalid;
            }
            DeviceTransactionState::Pending | DeviceTransactionState::Approved { .. } => {}
        }

        // Enforce server-side polling frequency floor.
        if let Some(last) = tx.last_polled_at {
            if now < last + tx.min_poll_interval {
                let next_interval = (tx.min_poll_interval + self.policy.slow_down_step)
                    .min(self.policy.max_poll_interval);
                tx.min_poll_interval = next_interval;
                tx.last_polled_at = Some(now);
                return DevicePollOutcome::SlowDown {
                    interval: next_interval.num_seconds().max(1) as u64,
                };
            }
        }
        tx.last_polled_at = Some(now);

        match &tx.state {
            DeviceTransactionState::Pending => DevicePollOutcome::Pending {
                interval: tx.min_poll_interval.num_seconds().max(1) as u64,
            },
            DeviceTransactionState::Approved { user_id } => {
                let claimed_user = user_id.clone();
                if let Some(code_digest) = tx.user_code_digest.take() {
                    self.user_code_index.remove(&code_digest);
                }
                tx.confirmations.clear();
                tx.state = DeviceTransactionState::Consumed;
                DevicePollOutcome::Claimed {
                    user_id: claimed_user,
                }
            }
            DeviceTransactionState::Denied
            | DeviceTransactionState::Cancelled
            | DeviceTransactionState::Consumed => unreachable!(),
        }
    }

    pub(crate) fn cancel(&mut self, device_code: &str, now: DateTime<Utc>) -> bool {
        self.purge_expired(now);
        if device_code.len() != 64 || !device_code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return false;
        }
        let device_digest = crate::authentication::digest_secret(device_code);
        let Some(tx) = self.transactions.get_mut(&device_digest) else {
            return false;
        };
        if tx.expires_at <= now {
            if let Some(code_digest) = tx.user_code_digest.take() {
                self.user_code_index.remove(&code_digest);
            }
            self.transactions.remove(&device_digest);
            return false;
        }
        match tx.state {
            DeviceTransactionState::Pending | DeviceTransactionState::Approved { .. } => {
                if let Some(code_digest) = tx.user_code_digest.take() {
                    self.user_code_index.remove(&code_digest);
                }
                tx.confirmations.clear();
                tx.state = DeviceTransactionState::Cancelled;
                true
            }
            DeviceTransactionState::Denied
            | DeviceTransactionState::Cancelled
            | DeviceTransactionState::Consumed => false,
        }
    }
}

fn generate_user_code() -> String {
    let alphabet_len = USER_CODE_ALPHABET.len();
    let max_unbiased = (256 / alphabet_len) * alphabet_len;
    let mut code = String::with_capacity(USER_CODE_LEN + 1);
    let mut produced = 0;
    while produced < USER_CODE_LEN {
        for byte in uuid::Uuid::new_v4().into_bytes() {
            if usize::from(byte) < max_unbiased {
                if produced == 4 {
                    code.push('-');
                }
                code.push(USER_CODE_ALPHABET[usize::from(byte) % alphabet_len] as char);
                produced += 1;
                if produced == USER_CODE_LEN {
                    break;
                }
            }
        }
    }
    code
}

pub(crate) fn normalize_user_code(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

fn sanitize_client_label(raw: Option<&str>) -> String {
    let cleaned: String = raw
        .unwrap_or("")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_CLIENT_LABEL_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Holon CLI".to_string()
    } else {
        trimmed.to_string()
    }
}

fn oidc_public_origin(state: &AppState) -> Result<String, (StatusCode, Json<Value>)> {
    let auth = &state.host.config().auth;
    if auth.mode != crate::authentication::AuthenticationMode::Oidc {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "device login requires OIDC authentication"})),
        ));
    }
    let redirect_uri = auth
        .oidc
        .as_ref()
        .and_then(|oidc| oidc.redirect_uri.as_deref())
        .filter(|uri| !uri.trim().is_empty())
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({"error": "device login requires configured OIDC redirect_uri"})),
            )
        })?;
    let parsed = Url::parse(redirect_uri).map_err(|error| {
        error_response(anyhow!("invalid configured OIDC redirect_uri: {error}"))
    })?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| error_response(anyhow!("configured OIDC redirect_uri has no host")))?;
    let host_formatted = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let origin = match parsed.port() {
        Some(port) => format!("{scheme}://{host_formatted}:{port}"),
        None => format!("{scheme}://{host_formatted}"),
    };
    Ok(origin)
}

fn single_header_str<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

fn urls_same_origin(left: &Url, right: &Url) -> bool {
    left.scheme().eq_ignore_ascii_case(right.scheme())
        && left
            .host_str()
            .zip(right.host_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && left.port_or_known_default() == right.port_or_known_default()
}

/// Unconditional same-origin and anti-CSRF guard for browser device authorization POSTs.
/// Applies even when `api.csrf.trusted_origins` is empty.
pub(crate) fn device_browser_csrf_allowed(
    headers: &HeaderMap,
    state: &AppState,
    node_origin: &str,
) -> bool {
    let sec_fetch_site = single_header_str(headers, &SEC_FETCH_SITE);
    if headers.get_all(&SEC_FETCH_SITE).iter().count() > 1 {
        return false;
    }
    if let Some(site) = sec_fetch_site {
        if !site.eq_ignore_ascii_case("same-origin") {
            return false;
        }
    }

    let Ok(expected_origin) = Url::parse(node_origin) else {
        return false;
    };
    let trusted = &state.host.config().stored_config.api.csrf.trusted_origins;

    let origin_matches = |candidate: &Url| -> bool {
        if !matches!(candidate.scheme(), "http" | "https")
            || candidate.host().is_none()
            || !candidate.username().is_empty()
            || candidate.password().is_some()
        {
            return false;
        }
        if urls_same_origin(candidate, &expected_origin) {
            return true;
        }
        trusted
            .iter()
            .filter_map(|raw| Url::parse(raw).ok())
            .any(|trusted_url| urls_same_origin(candidate, &trusted_url))
    };

    if headers.contains_key(&ORIGIN) {
        let Some(raw_origin) = single_header_str(headers, &ORIGIN) else {
            return false;
        };
        let Ok(parsed) = Url::parse(raw_origin) else {
            return false;
        };
        if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
            return false;
        }
        return origin_matches(&parsed);
    }

    if headers.contains_key(&REFERER) {
        let Some(raw_referer) = single_header_str(headers, &REFERER) else {
            return false;
        };
        let Ok(parsed) = Url::parse(raw_referer) else {
            return false;
        };
        return origin_matches(&parsed);
    }

    // Without Origin or Referer, require explicit Sec-Fetch-Site: same-origin.
    sec_fetch_site.is_some_and(|site| site.eq_ignore_ascii_case("same-origin"))
}

fn require_oidc_web_browser_session(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<
    (
        crate::authentication::AuthSessionRecord,
        crate::authentication::AuthUserRecord,
    ),
    (StatusCode, Json<Value>),
> {
    let Some(raw_cookie) = cookie_session_credential(headers) else {
        return Err(auth_required(
            "valid OIDC web browser session cookie is required",
        ));
    };
    let session = authenticate_session_credential(&raw_cookie, state)
        .map_err(authentication_error_response)?;
    if session.auth_method != "oidc" {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error": "device authorization requires a Web OIDC browser session"})),
        ));
    }
    let user = state
        .host
        .runtime_db()
        .authentication()
        .find_user_by_id(&session.user_id)
        .map_err(|err| authentication_error_response(AuthenticationError::Infrastructure(err)))?
        .ok_or_else(|| auth_required("authenticated user not found"))?;
    if user.disabled_at.is_some() {
        return Err(auth_required("authenticated user is disabled"));
    }
    Ok((session, user))
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DeviceLoginStartRequest {
    #[serde(default)]
    pub client_name: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceLoginStartResponse {
    pub verification_uri: String,
    pub user_code: String,
    pub device_code: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceLoginPollRequest {
    pub device_code: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceLoginPollPendingResponse {
    pub ok: bool,
    pub status: String,
    pub interval: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceLoginCancelRequest {
    pub device_code: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceLoginCancelResponse {
    pub ok: bool,
    pub cancelled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceLoginLookupRequest {
    pub user_code: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceLoginLookupResponse {
    pub ok: bool,
    pub confirmation_token: String,
    pub node_origin: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub client_label: String,
    pub expires_at: DateTime<Utc>,
    pub shared_permissions_summary: String,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceLoginDecision {
    Approve,
    Deny,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeviceLoginDecisionRequest {
    pub user_code: String,
    pub confirmation_token: String,
    pub decision: DeviceLoginDecision,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceLoginDecisionResponse {
    pub ok: bool,
    pub status: String,
}

pub async fn start_device_login(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<DeviceLoginStartRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let origin = oidc_public_origin(&state)?;
    let started = state
        .device_logins
        .lock()
        .map_err(|_| error_response(anyhow!("device login store unavailable")))?
        .start(request.client_name.as_deref(), Utc::now())
        .map_err(|err| match err {
            DeviceStoreError::RateLimited(msg) => {
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": msg})))
            }
            DeviceStoreError::InvalidOrExpired => {
                bad_request("unable to start device login transaction")
            }
        })?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(DeviceLoginStartResponse {
            verification_uri: format!("{origin}/device"),
            user_code: started.user_code,
            device_code: started.device_code,
            expires_in: started.expires_in,
            interval: started.interval,
        }),
    ))
}

pub async fn poll_device_login(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<DeviceLoginPollRequest>,
) -> Result<AxumResponse, (StatusCode, Json<Value>)> {
    let _ = oidc_public_origin(&state)?;
    let now = Utc::now();
    let outcome = state
        .device_logins
        .lock()
        .map_err(|_| error_response(anyhow!("device login store unavailable")))?
        .poll(&request.device_code, now);

    let no_store = [(CACHE_CONTROL, HeaderValue::from_static("no-store"))];
    match outcome {
        DevicePollOutcome::Pending { interval } => Ok((
            StatusCode::OK,
            no_store,
            Json(DeviceLoginPollPendingResponse {
                ok: false,
                status: "pending".to_string(),
                interval,
            }),
        )
            .into_response()),
        DevicePollOutcome::SlowDown { interval } => Ok((
            StatusCode::OK,
            no_store,
            Json(DeviceLoginPollPendingResponse {
                ok: false,
                status: "slow_down".to_string(),
                interval,
            }),
        )
            .into_response()),
        DevicePollOutcome::Claimed { user_id } => {
            let user = state
                .host
                .runtime_db()
                .authentication()
                .find_user_by_id(&user_id)
                .map_err(error_response)?
                .ok_or_else(|| auth_required("authenticated user not found"))?;
            if user.disabled_at.is_some() {
                return Err(auth_required("authenticated user is disabled"));
            }
            let session = crate::oidc::issue_session(
                state.host.runtime_db(),
                &state.host.config().auth,
                &user_id,
                "oidc_device",
                now,
            )
            .map_err(error_response)?;
            Ok((
                StatusCode::OK,
                no_store,
                Json(super::NativeSessionResponse {
                    credential: session.credential,
                    ok: true,
                    expires_at: session.record.expires_at,
                    user_id: session.record.user_id,
                }),
            )
                .into_response())
        }
        DevicePollOutcome::Denied => Ok((
            StatusCode::FORBIDDEN,
            no_store,
            Json(json!({
                "ok": false,
                "status": "denied",
                "error": "device authorization was denied",
            })),
        )
            .into_response()),
        DevicePollOutcome::Expired => Ok((
            StatusCode::GONE,
            no_store,
            Json(json!({
                "ok": false,
                "status": "expired",
                "error": "device authorization expired",
            })),
        )
            .into_response()),
        DevicePollOutcome::Cancelled => Ok((
            StatusCode::GONE,
            no_store,
            Json(json!({
                "ok": false,
                "status": "cancelled",
                "error": "device authorization was cancelled",
            })),
        )
            .into_response()),
        DevicePollOutcome::Invalid => Ok((
            StatusCode::UNAUTHORIZED,
            no_store,
            Json(json!({
                "ok": false,
                "status": "invalid",
                "error": "device authorization is invalid, expired, or already consumed",
            })),
        )
            .into_response()),
    }
}

pub async fn cancel_device_login(
    State(state): State<Arc<AppState>>,
    ApiJson(request): ApiJson<DeviceLoginCancelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let _ = oidc_public_origin(&state)?;
    let cancelled = state
        .device_logins
        .lock()
        .map_err(|_| error_response(anyhow!("device login store unavailable")))?
        .cancel(&request.device_code, Utc::now());
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(DeviceLoginCancelResponse {
            ok: true,
            cancelled,
        }),
    ))
}

pub async fn lookup_device_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<DeviceLoginLookupRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let node_origin = oidc_public_origin(&state)?;
    if !device_browser_csrf_allowed(&headers, &state, &node_origin) {
        return Err(http_error(
            StatusCode::FORBIDDEN,
            HttpErrorEnvelope::new(
                "csrf_origin_rejected",
                "cross-site or untrusted origin request rejected for device authorization",
            ),
        ));
    }
    let (session, user) = require_oidc_web_browser_session(&headers, &state)?;
    let looked_up = state
        .device_logins
        .lock()
        .map_err(|_| error_response(anyhow!("device login store unavailable")))?
        .lookup_for_browser(
            &request.user_code,
            &user.user_id,
            &session.session_digest,
            Utc::now(),
        )
        .map_err(|err| match err {
            DeviceStoreError::RateLimited(msg) => {
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": msg})))
            }
            DeviceStoreError::InvalidOrExpired => {
                bad_request("invalid or expired verification code")
            }
        })?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(DeviceLoginLookupResponse {
            ok: true,
            confirmation_token: looked_up.confirmation_token,
            node_origin,
            user_id: user.user_id,
            display_name: user.display_name,
            client_label: looked_up.client_label,
            expires_at: looked_up.expires_at,
            shared_permissions_summary: "Issues an independent revocable Holon Session for this node. Same-user CLI, TUI, and agents that can read this profile's session store share the login until you run `holon logout` or the session expires.".to_string(),
        }),
    ))
}

pub async fn decide_device_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<DeviceLoginDecisionRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    let node_origin = oidc_public_origin(&state)?;
    if !device_browser_csrf_allowed(&headers, &state, &node_origin) {
        return Err(http_error(
            StatusCode::FORBIDDEN,
            HttpErrorEnvelope::new(
                "csrf_origin_rejected",
                "cross-site or untrusted origin request rejected for device authorization",
            ),
        ));
    }
    let (session, user) = require_oidc_web_browser_session(&headers, &state)?;
    let status = state
        .device_logins
        .lock()
        .map_err(|_| error_response(anyhow!("device login store unavailable")))?
        .decide_for_browser(
            &request.user_code,
            &request.confirmation_token,
            request.decision,
            &user.user_id,
            &session.session_digest,
            Utc::now(),
        )
        .map_err(|err| match err {
            DeviceStoreError::RateLimited(msg) => {
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": msg})))
            }
            DeviceStoreError::InvalidOrExpired => {
                bad_request("invalid or expired verification code")
            }
        })?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(DeviceLoginDecisionResponse {
            ok: true,
            status: status.to_string(),
        }),
    ))
}

#[cfg(test)]
mod tests;
