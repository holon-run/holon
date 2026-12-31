//! Shared file-backed OAuth 2.0 Authorization Code + PKCE session store and
//! headless start/complete state machine.
//!
//! Used by both `holon config credentials oauth` (CLI) and the HTTP control
//! plane (`POST .../oauth/authorization-code/{start,complete}`) so both entry
//! points share the same `$HOLON_HOME/oauth_sessions` directory, file lock,
//! 15-minute TTL, single-use consumption, and credential store semantics.

use super::{
    build_token_state, parse_scopes, token_request, validate_url, OAuthIdentity, OAuthProvider,
    OAuthTokenResult,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use holon_config::{
    load_credential_store_at, save_credential_store_at, CredentialKind, CredentialProfileFile,
    CredentialStoreLock, OAuthCredentialState,
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use uuid::Uuid;

pub const OAUTH_SESSION_TTL_SECONDS: i64 = 15 * 60;
pub const OAUTH_CALLBACK_PATH: &str = "/oauth/callback";
pub const OAUTH_CREDENTIAL_LOCK_TIMEOUT: Duration = Duration::from_secs(20);

const MAX_SESSIONS: usize = 64;
const MAX_SESSION_BYTES: u64 = 64 * 1024;
const MAX_AUTH_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum OAuthAuthCodeError {
    #[error("invalid OAuth session ID")]
    InvalidSessionId,
    #[error("OAuth session not found")]
    SessionNotFound,
    #[error("{0}")]
    InvalidSession(String),
    #[error("too many pending OAuth sessions; finish a login or wait for expiry")]
    TooManySessions,
    #[error("OAuth session does not match the requested profile")]
    ProfileMismatch,
    #[error("OAuth session does not match the requested connector package")]
    ResourceMismatch,
    #[error("OAuth session expired; start a new login")]
    SessionExpired,
    #[error("{0}")]
    InvalidAuthorizationResponse(String),
    #[error("OAuth callback does not match the session redirect URI")]
    RedirectUriMismatch,
    #[error("OAuth callback state does not match the session")]
    StateMismatch,
    #[error("{0}")]
    IssuerMismatch(String),
    #[error("OAuth authorization was denied")]
    AuthorizationDenied,
    #[error("credential profile '{0}' already exists")]
    ProfileAlreadyExists(String),
    #[error("{0}")]
    TokenExchangeFailed(String),
    #[error("{0}")]
    CredentialStoreFailed(String),
    #[error(
        "configured callback_base_url is loopback-only and cannot be used for non-same-host Web GUI OAuth callbacks; set HOLON_CALLBACK_BASE_URL to a deployer-registered HTTPS URL (using {OAUTH_CALLBACK_PATH}) or run `holon config credentials oauth login` on the Holon host"
    )]
    CallbackBaseUrlLoopback,
    #[error(
        "Web GUI OAuth authorization-code login requires a deployer-configured non-loopback HTTPS HOLON_CALLBACK_BASE_URL pre-registered with the OAuth provider at <callback_base_url>{OAUTH_CALLBACK_PATH}"
    )]
    CallbackBaseUrlHttpsRequired,
}

#[derive(Serialize, Deserialize)]
pub struct OAuthSession {
    pub id: String,
    pub profile: String,
    pub redirect: String,
    pub issuer: Option<String>,
    pub require_issuer: bool,
    pub resource: String,
    pub token_endpoint: String,
    pub scopes: Vec<String>,
    pub identity: OAuthIdentity,
    pub verifier: String,
    pub state: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct CompletedOAuthProfile {
    pub profile: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<i64>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn random_token() -> String {
    let mut bytes = [0; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Resolve the fixed OAuth redirect URI for remote Web GUI authorization-code
/// login from the host's configured `callback_base_url` plus `/oauth/callback`.
///
/// Rejects loopback addresses (unavailable for non-same-host browsers) and any
/// empty, malformed, non-HTTPS, userinfo-bearing, query-bearing, or
/// fragment-bearing base URL. Never inspects browser headers, request payloads,
/// or package manifests.
pub fn resolve_remote_oauth_redirect_uri(
    callback_base_url: &str,
) -> Result<Url, OAuthAuthCodeError> {
    let trimmed = callback_base_url.trim();
    if trimmed.is_empty() {
        return Err(OAuthAuthCodeError::CallbackBaseUrlHttpsRequired);
    }
    if crate::callbacks::callback_base_url_is_loopback(trimmed) {
        return Err(OAuthAuthCodeError::CallbackBaseUrlLoopback);
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return Err(OAuthAuthCodeError::CallbackBaseUrlHttpsRequired);
    };
    let is_loopback_host = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost")
        }
        None => return Err(OAuthAuthCodeError::CallbackBaseUrlHttpsRequired),
    };
    if is_loopback_host {
        return Err(OAuthAuthCodeError::CallbackBaseUrlLoopback);
    }
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(OAuthAuthCodeError::CallbackBaseUrlHttpsRequired);
    }
    let mut redirect = parsed;
    let base_path = redirect.path().trim_end_matches('/');
    let fixed_path = if base_path.is_empty() {
        OAUTH_CALLBACK_PATH.to_owned()
    } else {
        format!("{base_path}{OAUTH_CALLBACK_PATH}")
    };
    redirect.set_path(&fixed_path);
    Ok(redirect)
}

/// Resolve effective OAuth scopes: explicit caller scopes win without merging;
/// otherwise fall back to discovered provider `scopes_supported`.
pub fn resolve_scopes(
    raw_explicit: &[String],
    explicit_scopes: Vec<String>,
    provider: &OAuthProvider,
) -> anyhow::Result<Vec<String>> {
    if !raw_explicit.is_empty() {
        return Ok(explicit_scopes);
    }
    match provider.scopes_supported.as_deref() {
        Some(advertised) => parse_scopes(advertised),
        None => Ok(Vec::new()),
    }
}

/// Build an Authorization Code + PKCE S256 session and authorization URL using
/// the caller-supplied `redirect` URI.
pub fn build_authorization_code_session(
    profile: String,
    provider: OAuthProvider,
    scopes: Vec<String>,
    identity: OAuthIdentity,
    redirect: Url,
) -> anyhow::Result<(OAuthSession, Url)> {
    let mut authorize = provider
        .authorize
        .clone()
        .ok_or_else(|| anyhow::anyhow!("OAuth authorization endpoint not found"))?;
    let verifier = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token();
    let scope = scopes.join(" ");
    const RESERVED: &[&str] = &[
        "response_type",
        "client_id",
        "redirect_uri",
        "state",
        "code_challenge",
        "code_challenge_method",
        "resource",
        "scope",
    ];
    if authorize
        .query_pairs()
        .any(|(name, _)| RESERVED.contains(&name.as_ref()))
    {
        anyhow::bail!("OAuth authorization endpoint query collides with protocol parameters");
    }
    {
        let mut query = authorize.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &identity.id)
            .append_pair("redirect_uri", redirect.as_str())
            .append_pair("resource", provider.resource.as_str())
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if !scope.is_empty() {
            query.append_pair("scope", &scope);
        }
    }
    let now = Utc::now().timestamp();
    Ok((
        OAuthSession {
            id: Uuid::new_v4().simple().to_string(),
            profile,
            redirect: redirect.to_string(),
            issuer: provider.issuer,
            require_issuer: provider.require_issuer,
            resource: provider.resource.to_string(),
            token_endpoint: provider.token.to_string(),
            scopes,
            identity,
            verifier,
            state,
            created_at: now,
            expires_at: now + OAUTH_SESSION_TTL_SECONDS,
        },
        authorize,
    ))
}

// All session operations are serialized by the credential store lock, so
// completing a session cannot race another completion or a profile logout.
pub struct OAuthSessions(PathBuf);

impl OAuthSessions {
    pub fn new(credentials: &Path) -> Result<Self, OAuthAuthCodeError> {
        let home = credentials.parent().ok_or_else(|| {
            OAuthAuthCodeError::InvalidSession("OAuth home directory missing".into())
        })?;
        Ok(Self(home.join("oauth_sessions")))
    }

    fn directory(&self, create: bool) -> Result<bool, OAuthAuthCodeError> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if create {
            if let Err(error) = builder.create(&self.0) {
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(OAuthAuthCodeError::CredentialStoreFailed(
                        "could not create OAuth session directory".into(),
                    ));
                }
            }
        }
        let metadata = match fs::symlink_metadata(&self.0) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(false),
            Err(_) => {
                return Err(OAuthAuthCodeError::InvalidSession(
                    "could not inspect OAuth session directory".into(),
                ))
            }
        };
        if !metadata.is_dir() {
            return Err(OAuthAuthCodeError::InvalidSession(
                "OAuth session path is not a directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(OAuthAuthCodeError::InvalidSession(
                    "OAuth session directory must be private".into(),
                ));
            }
        }
        Ok(true)
    }

    fn path(&self, id: &str) -> Result<PathBuf, OAuthAuthCodeError> {
        if !valid_id(id) {
            return Err(OAuthAuthCodeError::InvalidSessionId);
        }
        Ok(self.0.join(format!("{id}.json")))
    }

    pub fn save(&self, session: &OAuthSession) -> Result<(), OAuthAuthCodeError> {
        self.directory(true)?;
        if self.purge(None)? >= MAX_SESSIONS {
            return Err(OAuthAuthCodeError::TooManySessions);
        }
        let bytes = serde_json::to_vec(session).map_err(|_| {
            OAuthAuthCodeError::InvalidSession("could not encode OAuth session".into())
        })?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            return Err(OAuthAuthCodeError::InvalidSession(
                "OAuth session exceeds size limit".into(),
            ));
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.0).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed("could not create OAuth session file".into())
        })?;
        file.write_all(&bytes).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed("could not write OAuth session file".into())
        })?;
        file.as_file().sync_all().map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed("could not flush OAuth session file".into())
        })?;
        file.persist_noclobber(self.path(&session.id)?)
            .map_err(|_| {
                OAuthAuthCodeError::CredentialStoreFailed(
                    "could not persist OAuth session file".into(),
                )
            })?;
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<OAuthSession, OAuthAuthCodeError> {
        let path = self.path(id)?;
        if !self.directory(false)? {
            return Err(OAuthAuthCodeError::SessionNotFound);
        }
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| OAuthAuthCodeError::SessionNotFound)?;
        if !metadata.is_file() || metadata.len() > MAX_SESSION_BYTES {
            return Err(OAuthAuthCodeError::InvalidSession(
                "invalid OAuth session file".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(OAuthAuthCodeError::InvalidSession(
                    "OAuth session file must be private".into(),
                ));
            }
        }
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| OAuthAuthCodeError::SessionNotFound)?
            .take(MAX_SESSION_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                OAuthAuthCodeError::InvalidSession("could not read OAuth session file".into())
            })?;
        if bytes.len() as u64 > MAX_SESSION_BYTES {
            return Err(OAuthAuthCodeError::InvalidSession(
                "OAuth session exceeds size limit".into(),
            ));
        }
        let session: OAuthSession = serde_json::from_slice(&bytes)
            .map_err(|_| OAuthAuthCodeError::InvalidSession("invalid OAuth session file".into()))?;
        if session.id != id
            || session.expires_at.saturating_sub(session.created_at) != OAUTH_SESSION_TTL_SECONDS
        {
            return Err(OAuthAuthCodeError::InvalidSession(
                "invalid OAuth session".into(),
            ));
        }
        Ok(session)
    }

    pub fn consume(&self, id: &str) -> Result<(), OAuthAuthCodeError> {
        fs::remove_file(self.path(id)?).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed("could not consume OAuth session".into())
        })
    }

    pub fn purge(&self, profile: Option<&str>) -> Result<usize, OAuthAuthCodeError> {
        if !self.directory(false)? {
            return Ok(0);
        }
        let mut remaining = 0;
        let now = Utc::now().timestamp();
        let entries = fs::read_dir(&self.0).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed(
                "could not read OAuth session directory".into(),
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|_| {
                OAuthAuthCodeError::CredentialStoreFailed(
                    "could not read OAuth session directory".into(),
                )
            })?;
            let filename = entry.file_name();
            let Some(id) = filename
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            let session = self.load(id)?;
            if session.expired(now) || profile == Some(session.profile.as_str()) {
                self.consume(id)?;
            } else {
                remaining += 1;
            }
        }
        Ok(remaining)
    }
}

impl OAuthSession {
    pub fn expired(&self, now: i64) -> bool {
        self.created_at > now || self.expires_at <= now
    }

    pub fn authorization_code(
        &self,
        input: &str,
        allow_raw: bool,
    ) -> Result<String, OAuthAuthCodeError> {
        let input = input.trim();
        if input.is_empty()
            || input.len() > MAX_AUTH_RESPONSE_BYTES
            || input.chars().any(char::is_control)
        {
            return Err(OAuthAuthCodeError::InvalidAuthorizationResponse(
                "invalid OAuth authorization response".into(),
            ));
        }
        let Ok(callback) = Url::parse(input) else {
            if allow_raw
                && !input.contains([':', '/', '?', '#', '&', '='])
                && !input.chars().any(char::is_whitespace)
            {
                return Ok(input.to_owned());
            }
            return Err(OAuthAuthCodeError::InvalidAuthorizationResponse(
                "expected a full OAuth callback URL or a raw authorization code".into(),
            ));
        };
        let redirect = Url::parse(&self.redirect).map_err(|_| {
            OAuthAuthCodeError::InvalidSession("invalid OAuth session redirect".into())
        })?;
        let mut base = callback.clone();
        base.set_query(None);
        if base != redirect {
            return Err(OAuthAuthCodeError::RedirectUriMismatch);
        }
        let mut code = None;
        let mut state = None;
        let mut issuer = None;
        let mut denied = false;
        for (key, value) in callback.query_pairs() {
            let field = match key.as_ref() {
                "code" => &mut code,
                "state" => &mut state,
                "iss" => &mut issuer,
                "error" => {
                    denied = true;
                    continue;
                }
                _ => continue,
            };
            if field.replace(value.into_owned()).is_some() {
                return Err(OAuthAuthCodeError::InvalidAuthorizationResponse(
                    "duplicate OAuth callback parameters".into(),
                ));
            }
        }
        if state.as_deref() != Some(self.state.as_str()) {
            return Err(OAuthAuthCodeError::StateMismatch);
        }
        if self.require_issuer || issuer.is_some() {
            if let Some(expected) = &self.issuer {
                if issuer.as_deref() != Some(expected) {
                    return Err(OAuthAuthCodeError::IssuerMismatch(
                        "OAuth callback issuer does not match the session".into(),
                    ));
                }
            } else {
                return Err(OAuthAuthCodeError::IssuerMismatch(
                    "OAuth session has no issuer to validate the callback".into(),
                ));
            }
        }
        if denied {
            return Err(OAuthAuthCodeError::AuthorizationDenied);
        }
        code.filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
            .ok_or_else(|| {
                OAuthAuthCodeError::InvalidAuthorizationResponse(
                    "OAuth callback did not contain a valid authorization code".into(),
                )
            })
    }
}

/// Complete an OAuth Authorization Code + PKCE session using the shared
/// credential store lock held across validation, single-use session
/// consumption, token exchange, and credential persistence so a concurrent
/// logout or completion cannot interleave and leave a resurrected profile.
///
/// Lock ownership moves into each `spawn_blocking` phase and returns with its
/// result, so cancelling the outer future while a blocking load/consume or
/// credential-save task is already running never releases the lock early.
#[allow(clippy::too_many_arguments)]
pub async fn complete_authorization_code_session(
    credential_path: &Path,
    profile: &str,
    session_id: &str,
    expected_resource: Option<&Url>,
    allow_overwrite: bool,
    lock_timeout: Duration,
    http: &Client,
    select_code: impl FnOnce(&OAuthSession) -> Result<String, OAuthAuthCodeError> + Send + 'static,
) -> Result<CompletedOAuthProfile, OAuthAuthCodeError> {
    let load_path = credential_path.to_owned();
    let profile_owned = profile.to_owned();
    let session_id_owned = session_id.to_owned();
    let expected_resource_str = expected_resource.map(|url| url.as_str().to_owned());

    let (lock, session, code, endpoint) = tokio::task::spawn_blocking(move || {
        let lock =
            CredentialStoreLock::acquire_blocking(&load_path, lock_timeout).map_err(|_| {
                OAuthAuthCodeError::CredentialStoreFailed(
                    "could not lock Holon credential store".into(),
                )
            })?;
        let sessions = OAuthSessions::new(&load_path)?;
        let session = sessions.load(&session_id_owned)?;
        if session.profile != profile_owned {
            return Err(OAuthAuthCodeError::ProfileMismatch);
        }
        if let Some(expected) = expected_resource_str.as_deref() {
            if session.resource != expected {
                return Err(OAuthAuthCodeError::ResourceMismatch);
            }
        }
        if session.expired(Utc::now().timestamp()) {
            sessions.consume(&session_id_owned)?;
            return Err(OAuthAuthCodeError::SessionExpired);
        }
        if !allow_overwrite {
            let store = load_credential_store_at(&load_path).map_err(|_| {
                OAuthAuthCodeError::CredentialStoreFailed(
                    "could not read Holon credential store".into(),
                )
            })?;
            if store.profiles.contains_key(&profile_owned) {
                return Err(OAuthAuthCodeError::ProfileAlreadyExists(profile_owned));
            }
        }
        let code = select_code(&session)?;
        let endpoint = validate_url(&session.token_endpoint, "token endpoint")
            .map_err(|error| OAuthAuthCodeError::InvalidSession(error.to_string()))?;
        // A validated callback consumes the session before exchange, even when
        // the exchange fails, while the credential store lock remains owned by
        // this task and returned to the caller so neither concurrent completion
        // nor logout can race with this write.
        sessions.consume(&session_id_owned)?;
        Ok((lock, session, code, endpoint))
    })
    .await
    .map_err(|_| {
        OAuthAuthCodeError::CredentialStoreFailed("OAuth session load task failed".into())
    })??;

    let token = match token_request(
        http,
        &endpoint,
        &session.identity,
        vec![
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &session.redirect),
            ("resource", &session.resource),
            ("code_verifier", &session.verifier),
        ],
        false,
    )
    .await
    {
        Ok(OAuthTokenResult::Issued(token)) => token,
        Ok(_) => {
            return Err(OAuthAuthCodeError::TokenExchangeFailed(
                "unexpected OAuth token response".into(),
            ))
        }
        Err(error) => return Err(OAuthAuthCodeError::TokenExchangeFailed(error.to_string())),
    };

    let state = build_token_state(
        &endpoint,
        Some(&session.resource),
        session.identity,
        session.scopes,
        None,
        token,
    )
    .map_err(|error| OAuthAuthCodeError::TokenExchangeFailed(error.to_string()))?;

    let saved_scopes = state.scopes.clone();
    let saved_expires_at = state.expires_at;
    let save_path = credential_path.to_owned();
    let save_profile = profile.to_owned();
    tokio::task::spawn_blocking(move || {
        // Move `lock` into the blocking closure so cancelling the outer future
        // after submitting this task cannot release the credential store lock
        // until the save finishes.
        let _lock = lock;
        save_oauth_profile_locked(&save_path, &save_profile, state, allow_overwrite)
    })
    .await
    .map_err(|_| {
        OAuthAuthCodeError::CredentialStoreFailed("OAuth credential save task failed".into())
    })??;

    Ok(CompletedOAuthProfile {
        profile: profile.to_owned(),
        scopes: saved_scopes,
        expires_at: saved_expires_at,
    })
}

/// Remove an OAuth credential profile and purge any pending sessions for it
/// under the shared credential store lock.
pub async fn logout_oauth_profile(
    credential_path: &Path,
    profile: &str,
    lock_timeout: Duration,
) -> Result<(), OAuthAuthCodeError> {
    let path = credential_path.to_owned();
    let profile = profile.to_owned();
    tokio::task::spawn_blocking(move || {
        let _lock = CredentialStoreLock::acquire_blocking(&path, lock_timeout).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed(
                "could not lock Holon credential store".into(),
            )
        })?;
        let mut store = load_credential_store_at(&path).map_err(|_| {
            OAuthAuthCodeError::CredentialStoreFailed(
                "could not read Holon credential store".into(),
            )
        })?;
        if store
            .unbound_profile(&profile)
            .map_err(|error| OAuthAuthCodeError::CredentialStoreFailed(error.to_string()))?
            .is_some_and(|entry| entry.kind != CredentialKind::OAuth)
        {
            return Err(OAuthAuthCodeError::CredentialStoreFailed(
                "cannot log out a non-OAuth profile".into(),
            ));
        }
        OAuthSessions::new(&path)?.purge(Some(&profile))?;
        if store.profiles.remove(&profile).is_some() {
            save_credential_store_at(&path, &store).map_err(|_| {
                OAuthAuthCodeError::CredentialStoreFailed(
                    "could not save Holon credential store".into(),
                )
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|_| OAuthAuthCodeError::CredentialStoreFailed("OAuth logout task failed".into()))?
}

#[cfg(any(test, feature = "http-test-support"))]
mod test_support {
    use std::collections::HashMap;
    use std::sync::{mpsc, Mutex, OnceLock};

    struct SaveBarrier {
        entered_tx: mpsc::SyncSender<()>,
        release_rx: mpsc::Receiver<()>,
    }

    fn save_barriers() -> &'static Mutex<HashMap<String, SaveBarrier>> {
        static BARRIERS: OnceLock<Mutex<HashMap<String, SaveBarrier>>> = OnceLock::new();
        BARRIERS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Scoped RAII test barrier that pauses `save_oauth_profile_locked` for a
    /// specific profile right before it reads/writes `credentials.json`.
    pub struct TestSaveBarrierGuard {
        profile: String,
    }

    impl TestSaveBarrierGuard {
        pub fn new(profile: impl Into<String>) -> (Self, mpsc::Receiver<()>, mpsc::SyncSender<()>) {
            let profile = profile.into();
            let (entered_tx, entered_rx) = mpsc::sync_channel(1);
            let (release_tx, release_rx) = mpsc::sync_channel(1);
            save_barriers().lock().expect("save barriers").insert(
                profile.clone(),
                SaveBarrier {
                    entered_tx,
                    release_rx,
                },
            );
            (Self { profile }, entered_rx, release_tx)
        }
    }

    impl Drop for TestSaveBarrierGuard {
        fn drop(&mut self) {
            save_barriers()
                .lock()
                .expect("save barriers")
                .remove(&self.profile);
        }
    }

    pub(super) fn pause_before_save(profile: &str) {
        let barrier = save_barriers()
            .lock()
            .expect("save barriers")
            .remove(profile);
        if let Some(barrier) = barrier {
            let _ = barrier.entered_tx.send(());
            let _ = barrier.release_rx.recv();
        }
    }
}

#[cfg(any(test, feature = "http-test-support"))]
pub use test_support::TestSaveBarrierGuard;

fn save_oauth_profile_locked(
    credential_path: &Path,
    profile: &str,
    state: OAuthCredentialState,
    allow_overwrite: bool,
) -> Result<(), OAuthAuthCodeError> {
    #[cfg(any(test, feature = "http-test-support"))]
    test_support::pause_before_save(profile);

    let mut store = load_credential_store_at(credential_path).map_err(|_| {
        OAuthAuthCodeError::CredentialStoreFailed("could not read Holon credential store".into())
    })?;
    if !allow_overwrite && store.profiles.contains_key(profile) {
        return Err(OAuthAuthCodeError::ProfileAlreadyExists(profile.to_owned()));
    }
    let access_token = state
        .access_token
        .clone()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| {
            OAuthAuthCodeError::TokenExchangeFailed("OAuth access token missing".into())
        })?;
    let mut entry = if allow_overwrite {
        store
            .unbound_profile(profile)
            .map_err(|error| OAuthAuthCodeError::CredentialStoreFailed(error.to_string()))?
            .cloned()
            .filter(|entry| entry.kind == CredentialKind::OAuth)
            .unwrap_or_else(|| CredentialProfileFile::new(CredentialKind::OAuth, String::new()))
    } else {
        CredentialProfileFile::new(CredentialKind::OAuth, String::new())
    };
    entry.material = access_token;
    entry.oauth = Some(state);
    store.profiles.insert(profile.to_owned(), entry);
    save_credential_store_at(credential_path, &store).map_err(|_| {
        OAuthAuthCodeError::CredentialStoreFailed("could not save Holon credential store".into())
    })?;
    Ok(())
}
