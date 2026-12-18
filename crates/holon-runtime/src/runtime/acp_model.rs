use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::{Context, Result};
use holon_acp::harness::SandboxMode;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::RuntimeHandle;
use crate::{
    runtime_db::RuntimeDb,
    system::WorkspaceAccessMode,
    types::{AgentExecutionDriver, AgentIdentityRecord, AgentRegistryStatus, AgentState},
};
use holon_domain::{
    AcpModelAttempt, AcpModelChoice, AcpModelChoicesSource, AcpModelSource, AcpModelView,
    AcpThinkingChoice,
};
use serde::{Deserialize, Serialize};

/// Default upper bound for one explicit ACP model refresh probe.
pub(crate) const ACP_MODEL_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

/// Host environment variables (in addition to each profile's `api_key_env`)
/// whose values can change which account, credentials, or upstream endpoint an
/// ACP harness reaches.
const FINGERPRINT_HOST_ENV_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelRequest {
    revision: i64,
    model: Option<String>,
    thinking_revision: i64,
    thinking_level: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpModelFieldUpdate {
    Keep,
    Set(String),
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpModelRequestPatch {
    pub model: AcpModelFieldUpdate,
    pub thinking_level: AcpModelFieldUpdate,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LastConfirmedAcpState {
    pub(crate) model: Option<String>,
    pub(crate) thinking_level: Option<String>,
}

impl LastConfirmedAcpState {
    pub(crate) fn from_session(session: Option<&crate::types::AcpSessionState>) -> Self {
        Self {
            model: session.and_then(|s| s.current_model.clone()),
            thinking_level: session.and_then(|s| s.current_thinking_level.clone()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedAcpThinkingChoices {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) default_choices: Vec<AcpThinkingChoice>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) by_model: BTreeMap<String, Vec<AcpThinkingChoice>>,
}

impl CachedAcpThinkingChoices {
    pub(crate) fn choices_for_model(&self, model: Option<&str>) -> &[AcpThinkingChoice] {
        if let Some(model) = model {
            if let Some(choices) = self.by_model.get(model) {
                return choices;
            }
        }
        &self.default_choices
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.default_choices.is_empty() && self.by_model.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CachedAcpProfileChoices {
    pub(crate) models: Vec<AcpModelChoice>,
    pub(crate) thinking: CachedAcpThinkingChoices,
}

pub(crate) fn thinking_level_supported_by_choices(
    requested: &str,
    choices: &[AcpThinkingChoice],
) -> bool {
    let session_choices: Vec<holon_acp::SessionThinkingChoice> = choices
        .iter()
        .map(|choice| holon_acp::SessionThinkingChoice {
            value: choice.value.clone(),
            name: choice.name.clone(),
        })
        .collect();
    let wire = holon_acp::resolve_thinking_level_wire_value(requested, &session_choices);
    choices.iter().any(|choice| choice.value == wire)
}

/// Stable cache key for persisted ACP model choices.
///
/// The fingerprint captures the resolved executable, arguments, sandbox mode
/// (plus execution root when sandboxed), profile env overrides, and hashed
/// credential/account host env vars without ever storing secret values.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AcpModelCacheKey {
    pub(crate) profile_name: String,
    pub(crate) config_fingerprint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AcpProbeChoices {
    pub(crate) models: Vec<AcpModelChoice>,
    pub(crate) current_model: Option<String>,
    pub(crate) thinking_choices: Vec<AcpThinkingChoice>,
    pub(crate) has_thinking_advertisement: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AcpModelProbeObservation {
    Advertised(AcpProbeChoices),
    NotAdvertised,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpModelRefreshOutcome {
    pub agent_id: String,
    pub profile: String,
    pub choices: Vec<AcpModelChoice>,
    pub thinking_choices: Vec<AcpThinkingChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpModelRefreshError {
    NotFound { agent_id: String },
    NotAcpAgent { agent_id: String },
    ProbeFailed { message: String },
    Runtime(String),
}

impl std::fmt::Display for AcpModelRefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { agent_id } => write!(f, "agent `{agent_id}` not found"),
            Self::NotAcpAgent { agent_id } => {
                write!(
                    f,
                    "model refresh is only supported for ACP agents (agent `{agent_id}`)"
                )
            }
            Self::ProbeFailed { message } => f.write_str(message),
            Self::Runtime(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for AcpModelRefreshError {}

/// Single-flight coordinator for explicit ACP model refresh probes.
///
/// Concurrent callers for the same `(profile_name, config_fingerprint)` share
/// one bounded harness probe. If every waiter cancels before completion, the
/// flight's cancellation token fires so the probe reaps its child process group.
#[derive(Clone, Default)]
pub(crate) struct AcpModelRefreshCoordinator {
    inflight: Arc<Mutex<HashMap<AcpModelCacheKey, Arc<RefreshFlight>>>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RefreshFlightChoices {
    pub(crate) models: Vec<AcpModelChoice>,
    pub(crate) thinking_choices: Vec<AcpThinkingChoice>,
}

struct RefreshFlight {
    tx: watch::Sender<Option<std::result::Result<RefreshFlightChoices, String>>>,
    cancel: CancellationToken,
    waiters: AtomicUsize,
}

struct WaiterGuard {
    flight: Arc<RefreshFlight>,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if self.flight.waiters.fetch_sub(1, Ordering::AcqRel) == 1
            && self.flight.tx.borrow().is_none()
        {
            self.flight.cancel.cancel();
        }
    }
}

struct FlightCleanupGuard {
    inflight: Arc<Mutex<HashMap<AcpModelCacheKey, Arc<RefreshFlight>>>>,
    key: AcpModelCacheKey,
    flight: Arc<RefreshFlight>,
}

impl Drop for FlightCleanupGuard {
    fn drop(&mut self) {
        if self.flight.tx.borrow().is_none() {
            let _ = self.flight.tx.send(Some(Err(
                "ACP model refresh terminated unexpectedly".to_string()
            )));
        }
        let mut guard = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.flight))
        {
            guard.remove(&self.key);
        }
    }
}

impl AcpModelRefreshCoordinator {
    pub(crate) async fn run_single_flight<F, Fut>(
        &self,
        key: AcpModelCacheKey,
        probe: F,
    ) -> std::result::Result<RefreshFlightChoices, String>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<RefreshFlightChoices>> + Send + 'static,
    {
        let (flight, mut rx) = {
            let mut guard = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard
                .get(&key)
                .filter(|flight| !flight.cancel.is_cancelled())
                .cloned()
            {
                existing.waiters.fetch_add(1, Ordering::AcqRel);
                let rx = existing.tx.subscribe();
                (existing, rx)
            } else {
                let (tx, rx) = watch::channel(None);
                let flight = Arc::new(RefreshFlight {
                    tx,
                    cancel: CancellationToken::new(),
                    waiters: AtomicUsize::new(1),
                });
                guard.insert(key.clone(), flight.clone());
                let cleanup = FlightCleanupGuard {
                    inflight: self.inflight.clone(),
                    key,
                    flight: flight.clone(),
                };
                tokio::spawn(async move {
                    let cleanup = cleanup;
                    let result = probe(cleanup.flight.cancel.clone())
                        .await
                        .map_err(|error| error.to_string());
                    let _ = cleanup.flight.tx.send(Some(result));
                });
                (flight, rx)
            }
        };

        let _waiter = WaiterGuard { flight };
        let value = rx
            .wait_for(|slot| slot.is_some())
            .await
            .map_err(|_| "ACP model refresh ended unexpectedly".to_string())?;
        value
            .clone()
            .unwrap_or_else(|| Err("ACP model refresh produced no result".to_string()))
    }
}

fn is_holon_env_key(key: &str) -> bool {
    key.as_bytes()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"HOLON_"))
}

pub(crate) fn state_execution_root_and_access<'a>(
    state: &'a AgentState,
    fallback_agent_home: Option<&'a Path>,
) -> (Option<&'a Path>, Option<WorkspaceAccessMode>) {
    if let Some(entry) = state.active_workspace_entry.as_ref() {
        (
            Some(entry.execution_root.as_path()),
            Some(entry.access_mode),
        )
    } else {
        (
            fallback_agent_home,
            Some(WorkspaceAccessMode::ExclusiveWrite),
        )
    }
}

pub(crate) fn resolve_acp_model_cache_key(
    driver: &AgentExecutionDriver,
    config: &crate::config::AcpConfigFile,
    execution_root: Option<&Path>,
    access_mode: Option<WorkspaceAccessMode>,
) -> Option<AcpModelCacheKey> {
    let host_env: BTreeMap<String, String> = std::env::vars().collect();
    compute_acp_model_cache_key_with_env(driver, config, execution_root, access_mode, &host_env)
}

pub(crate) fn compute_acp_model_cache_key_with_env(
    driver: &AgentExecutionDriver,
    config: &crate::config::AcpConfigFile,
    execution_root: Option<&Path>,
    access_mode: Option<WorkspaceAccessMode>,
    host_env: &BTreeMap<String, String>,
) -> Option<AcpModelCacheKey> {
    if driver.is_native() {
        return None;
    }
    let profile_name = driver
        .harness_profile
        .as_deref()
        .or(config.default_harness_profile.as_deref())?;
    let registry = holon_acp::AcpHarnessRegistry::with_builtin_profiles();
    let mut spec = registry.get(profile_name)?.clone();
    let overrides = config.profile(profile_name);
    if let Some(overrides) = overrides {
        if let Some(program) = &overrides.program {
            spec.program = program.clone();
        }
        if let Some(args) = &overrides.args {
            let mut merged = args.clone();
            merged.extend(spec.default_args.iter().cloned());
            spec.default_args = merged;
        }
    }

    let sandbox = match overrides.and_then(|profile| profile.sandbox.as_deref()) {
        Some(raw) => match raw.trim() {
            "read_only" => SandboxMode::ReadOnly,
            "workspace_write" => SandboxMode::WorkspaceWrite,
            "full_access" => SandboxMode::FullAccess,
            _ => return None,
        },
        None => {
            if profile_name == holon_acp::antigravity::NAME {
                SandboxMode::FullAccess
            } else {
                match access_mode.unwrap_or(WorkspaceAccessMode::ExclusiveWrite) {
                    WorkspaceAccessMode::SharedRead => SandboxMode::ReadOnly,
                    WorkspaceAccessMode::ExclusiveWrite => SandboxMode::WorkspaceWrite,
                }
            }
        }
    };

    let filtered_host = spec.filter_env(host_env);
    let mut effective_env = BTreeMap::new();
    for (key, value) in filtered_host {
        if is_holon_env_key(&key) {
            continue;
        }
        let is_credential = spec.api_key_env.iter().any(|allowed| allowed == &key);
        let is_identity_or_proxy = FINGERPRINT_HOST_ENV_KEYS.contains(&key.as_str());
        if is_credential || is_identity_or_proxy {
            effective_env.insert(key, value);
        }
    }
    if let Some(profile_env) = overrides.and_then(|profile| profile.env.as_ref()) {
        for (key, value) in profile_env {
            if !is_holon_env_key(key) {
                effective_env.insert(key.clone(), value.clone());
            }
        }
    }

    let mut hasher = Sha256::new();
    let feed = |hasher: &mut Sha256, tag: &str, value: &str| {
        hasher.update(tag.as_bytes());
        hasher.update(b"=");
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
        hasher.update(b"\0");
    };
    feed(&mut hasher, "version", "acp-model-cache-v1");
    feed(&mut hasher, "profile", profile_name);
    feed(&mut hasher, "program", &spec.program);
    for arg in &spec.default_args {
        feed(&mut hasher, "arg", arg);
    }
    feed(&mut hasher, "sandbox", sandbox.key());
    if sandbox != SandboxMode::FullAccess {
        if let Some(root) = execution_root {
            feed(&mut hasher, "execution_root", &root.to_string_lossy());
        } else {
            // Without an execution root we cannot safely share a sandboxed
            // profile cache across agents.
            return None;
        }
    }
    for (key, value) in &effective_env {
        feed(&mut hasher, "env_k", key);
        feed(&mut hasher, "env_v", value);
    }

    let digest = hasher.finalize();
    let config_fingerprint = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(AcpModelCacheKey {
        profile_name: profile_name.to_owned(),
        config_fingerprint,
    })
}

pub(crate) fn read_request(
    db: &rusqlite::Connection,
    agent_id: &str,
    incarnation: u64,
) -> Result<ModelRequest> {
    Ok(db
        .query_row(
            "SELECT revision, model_id, thinking_revision, thinking_level
             FROM acp_model_requests WHERE agent_id = ?1 AND incarnation = ?2",
            params![agent_id, incarnation],
            |row| {
                Ok(ModelRequest {
                    revision: row.get(0)?,
                    model: row.get(1)?,
                    thinking_revision: row.get(2)?,
                    thinking_level: row.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

pub(crate) fn read_cached_choices(
    db: &rusqlite::Connection,
    key: &AcpModelCacheKey,
) -> Result<Option<CachedAcpProfileChoices>> {
    let raw: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT choices_json, thinking_choices_json FROM acp_profile_model_choices
             WHERE profile_name = ?1 AND config_fingerprint = ?2",
            params![key.profile_name, key.config_fingerprint],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match raw {
        Some((json, thinking_json)) => {
            let models = match serde_json::from_str::<Vec<AcpModelChoice>>(&json) {
                Ok(choices) => choices,
                Err(error) => {
                    tracing::warn!(
                        profile = %key.profile_name,
                        %error,
                        "ignoring corrupt cached ACP model choices"
                    );
                    return Ok(None);
                }
            };
            let thinking = match thinking_json {
                Some(raw_thinking) => {
                    match serde_json::from_str::<CachedAcpThinkingChoices>(&raw_thinking) {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            tracing::warn!(
                                profile = %key.profile_name,
                                %error,
                                "ignoring corrupt cached ACP thinking choices"
                            );
                            CachedAcpThinkingChoices::default()
                        }
                    }
                }
                None => CachedAcpThinkingChoices::default(),
            };
            Ok(Some(CachedAcpProfileChoices { models, thinking }))
        }
        None => Ok(None),
    }
}

impl RuntimeDb {
    pub(crate) fn acp_model_request_scoped(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<ModelRequest> {
        self.with_read(|db| read_request(db, agent_id, incarnation))
    }

    pub(crate) async fn acp_model_request(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<ModelRequest> {
        let agent_id = agent_id.to_owned();
        self.with_read_async(move |db| read_request(db, &agent_id, incarnation))
            .await
    }

    pub(crate) fn acp_model_request_and_cache_scoped(
        &self,
        agent_id: &str,
        incarnation: u64,
        cache_key: Option<&AcpModelCacheKey>,
    ) -> Result<(ModelRequest, Option<CachedAcpProfileChoices>)> {
        self.with_read(|db| {
            let request = read_request(db, agent_id, incarnation)?;
            let cached = match cache_key {
                Some(key) => read_cached_choices(db, key)?,
                None => None,
            };
            Ok((request, cached))
        })
    }

    pub(crate) async fn acp_model_request_and_cache(
        &self,
        agent_id: &str,
        incarnation: u64,
        cache_key: Option<AcpModelCacheKey>,
    ) -> Result<(ModelRequest, Option<CachedAcpProfileChoices>)> {
        let agent_id = agent_id.to_owned();
        self.with_read_async(move |db| {
            let request = read_request(db, &agent_id, incarnation)?;
            let cached = match cache_key.as_ref() {
                Some(key) => read_cached_choices(db, key)?,
                None => None,
            };
            Ok((request, cached))
        })
        .await
    }

    pub(crate) async fn acp_profile_model_choices(
        &self,
        key: &AcpModelCacheKey,
    ) -> Result<Option<CachedAcpProfileChoices>> {
        let key = key.clone();
        self.with_read_async(move |db| read_cached_choices(db, &key))
            .await
    }

    pub(crate) async fn save_acp_profile_model_choices(
        &self,
        key: AcpModelCacheKey,
        choices: Vec<AcpModelChoice>,
    ) -> Result<()> {
        self.save_acp_profile_choices_replace(key, choices, CachedAcpThinkingChoices::default())
            .await
    }

    pub(crate) async fn save_acp_profile_choices_refresh(
        &self,
        key: AcpModelCacheKey,
        probe: AcpProbeChoices,
    ) -> Result<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            db.transaction(|tx| {
                let existing = read_cached_choices(tx, &key)?;
                let mut thinking = existing
                    .as_ref()
                    .map(|c| c.thinking.clone())
                    .unwrap_or_default();
                if probe.has_thinking_advertisement {
                    thinking.default_choices = probe.thinking_choices.clone();
                    if let Some(model_id) = probe.current_model.as_deref() {
                        thinking
                            .by_model
                            .insert(model_id.to_owned(), probe.thinking_choices.clone());
                    }
                    // Retain learned per-model thinking choices for models still
                    // advertised by the refreshed harness; drop removed models.
                    if probe.models.is_empty() {
                        thinking.by_model.clear();
                    } else {
                        thinking
                            .by_model
                            .retain(|model_id, _| probe.models.iter().any(|m| m.id == *model_id));
                    }
                } else {
                    thinking = CachedAcpThinkingChoices::default();
                }

                if probe.models.is_empty() && thinking.is_empty() {
                    tx.execute(
                        "DELETE FROM acp_profile_model_choices
                         WHERE profile_name = ?1 AND config_fingerprint = ?2",
                        params![key.profile_name, key.config_fingerprint],
                    )?;
                } else {
                    let choices_json = serde_json::to_string(&probe.models)?;
                    let thinking_json = if thinking.is_empty() {
                        None
                    } else {
                        Some(serde_json::to_string(&thinking)?)
                    };
                    let observed_at =
                        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    tx.execute(
                        "INSERT INTO acp_profile_model_choices
                            (profile_name, config_fingerprint, choices_json, thinking_choices_json, observed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(profile_name, config_fingerprint) DO UPDATE SET
                            choices_json = excluded.choices_json,
                            thinking_choices_json = excluded.thinking_choices_json,
                            observed_at = excluded.observed_at",
                        params![
                            key.profile_name,
                            key.config_fingerprint,
                            choices_json,
                            thinking_json,
                            observed_at
                        ],
                    )?;
                }
                Ok(())
            })
        })
        .await
        .context("join ACP profile refresh choices write")?
    }

    pub(crate) async fn save_acp_profile_choices_replace(
        &self,
        key: AcpModelCacheKey,
        choices: Vec<AcpModelChoice>,
        thinking: CachedAcpThinkingChoices,
    ) -> Result<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            db.transaction(|tx| {
                if choices.is_empty() && thinking.is_empty() {
                    tx.execute(
                        "DELETE FROM acp_profile_model_choices
                         WHERE profile_name = ?1 AND config_fingerprint = ?2",
                        params![key.profile_name, key.config_fingerprint],
                    )?;
                } else {
                    let choices_json = serde_json::to_string(&choices)?;
                    let thinking_json = if thinking.is_empty() {
                        None
                    } else {
                        Some(serde_json::to_string(&thinking)?)
                    };
                    let observed_at =
                        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    tx.execute(
                        "INSERT INTO acp_profile_model_choices
                            (profile_name, config_fingerprint, choices_json, thinking_choices_json, observed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(profile_name, config_fingerprint) DO UPDATE SET
                            choices_json = excluded.choices_json,
                            thinking_choices_json = excluded.thinking_choices_json,
                            observed_at = excluded.observed_at",
                        params![
                            key.profile_name,
                            key.config_fingerprint,
                            choices_json,
                            thinking_json,
                            observed_at
                        ],
                    )?;
                }
                Ok(())
            })
        })
        .await
        .context("join ACP profile model choices write")?
    }

    pub(crate) async fn save_acp_profile_live_choices(
        &self,
        key: AcpModelCacheKey,
        models: Vec<AcpModelChoice>,
        has_model_advertisement: bool,
        current_model: Option<String>,
        thinking_choices: Vec<AcpThinkingChoice>,
        has_thinking_advertisement: bool,
    ) -> Result<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            db.transaction(|tx| {
                let existing = read_cached_choices(tx, &key)?;
                let mut next_models = if has_model_advertisement || !models.is_empty() {
                    models.clone()
                } else {
                    existing.as_ref().map(|c| c.models.clone()).unwrap_or_default()
                };
                let mut next_thinking = existing
                    .as_ref()
                    .map(|c| c.thinking.clone())
                    .unwrap_or_default();
                if has_thinking_advertisement {
                    if let Some(model_id) = current_model.as_deref() {
                        next_thinking
                            .by_model
                            .insert(model_id.to_owned(), thinking_choices.clone());
                    }
                    if next_thinking.default_choices.is_empty() && !thinking_choices.is_empty() {
                        next_thinking.default_choices = thinking_choices.clone();
                    } else if current_model.is_none() {
                        next_thinking.default_choices = thinking_choices.clone();
                    }
                }
                // Drop stale per-model entries for models no longer advertised.
                if has_model_advertisement && !next_models.is_empty() {
                    next_thinking
                        .by_model
                        .retain(|model_id, _| next_models.iter().any(|m| m.id == *model_id));
                } else if has_model_advertisement && next_models.is_empty() {
                    next_models.clear();
                    if !has_thinking_advertisement || thinking_choices.is_empty() {
                        next_thinking = CachedAcpThinkingChoices::default();
                    }
                }
                if next_models.is_empty() && next_thinking.is_empty() {
                    tx.execute(
                        "DELETE FROM acp_profile_model_choices
                         WHERE profile_name = ?1 AND config_fingerprint = ?2",
                        params![key.profile_name, key.config_fingerprint],
                    )?;
                } else {
                    let choices_json = serde_json::to_string(&next_models)?;
                    let thinking_json = if next_thinking.is_empty() {
                        None
                    } else {
                        Some(serde_json::to_string(&next_thinking)?)
                    };
                    let observed_at =
                        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    tx.execute(
                        "INSERT INTO acp_profile_model_choices
                            (profile_name, config_fingerprint, choices_json, thinking_choices_json, observed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(profile_name, config_fingerprint) DO UPDATE SET
                            choices_json = excluded.choices_json,
                            thinking_choices_json = excluded.thinking_choices_json,
                            observed_at = excluded.observed_at",
                        params![
                            key.profile_name,
                            key.config_fingerprint,
                            choices_json,
                            thinking_json,
                            observed_at
                        ],
                    )?;
                }
                Ok(())
            })
        })
        .await
        .context("join ACP profile live choices write")?
    }

    /// Does not load or notify an agent. The identity check and the write are
    /// serialized with deletion, recreation, and execution driver changes.
    pub async fn set_acp_model_request(
        &self,
        identity: AgentIdentityRecord,
        model_id: Option<String>,
    ) -> Result<bool> {
        let patch = AcpModelRequestPatch {
            model: match model_id {
                Some(id) => AcpModelFieldUpdate::Set(id),
                None => AcpModelFieldUpdate::Clear,
            },
            thinking_level: AcpModelFieldUpdate::Keep,
        };
        self.update_acp_model_request(identity, patch, None).await
    }

    /// Atomically update `model_id` and/or `thinking_level` for the current
    /// agent incarnation without loading or activating the agent.
    ///
    /// When switching `model_id` without specifying a new `thinking_level`, if
    /// `known_thinking_choices_for_target_model` is provided and the existing
    /// Agent-level `thinking_level` is not supported by that model, the stale
    /// Agent-level `thinking_level` override is automatically cleared.
    pub async fn update_acp_model_request(
        &self,
        identity: AgentIdentityRecord,
        patch: AcpModelRequestPatch,
        known_thinking_choices_for_target_model: Option<Vec<AcpThinkingChoice>>,
    ) -> Result<bool> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            let agent_id = &identity.agent_id;
            db.transaction(|tx| {
                let current: String = tx.query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get(0),
                )?;
                let current: AgentIdentityRecord = serde_json::from_str(&current)?;
                anyhow::ensure!(
                    current.status == AgentRegistryStatus::Active
                        && current.incarnation == identity.incarnation,
                    "agent identity changed while saving ACP model request"
                );
                let driver: Option<String> = tx
                    .query_row(
                        "SELECT json_extract(payload_json, '$.execution_driver') FROM agent_states WHERE agent_id = ?1",
                        [agent_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                let driver = driver
                    .map(|json| serde_json::from_str::<AgentExecutionDriver>(&json))
                    .transpose()?;
                if driver.is_none_or(|driver| driver.is_native()) {
                    return Ok(false);
                }

                let existing = read_request(tx, agent_id, identity.incarnation)?;
                let next_model = match &patch.model {
                    AcpModelFieldUpdate::Keep => existing.model.clone(),
                    AcpModelFieldUpdate::Set(model_id) => Some(model_id.clone()),
                    AcpModelFieldUpdate::Clear => None,
                };
                let next_thinking = match &patch.thinking_level {
                    AcpModelFieldUpdate::Set(level) => Some(level.clone()),
                    AcpModelFieldUpdate::Clear => None,
                    AcpModelFieldUpdate::Keep => match existing.thinking_level.as_deref() {
                        Some(old_level)
                            if matches!(patch.model, AcpModelFieldUpdate::Set(_))
                                && known_thinking_choices_for_target_model
                                    .as_deref()
                                    .is_some_and(|choices| {
                                        !thinking_level_supported_by_choices(old_level, choices)
                                    }) =>
                        {
                            None
                        }
                        _ => existing.thinking_level.clone(),
                    },
                };

                let init_thinking_rev = i64::from(next_thinking.is_some());
                tx.execute(
                    "INSERT INTO acp_model_requests
                        (agent_id, incarnation, revision, model_id, thinking_revision, thinking_level)
                     VALUES (?1, ?2, 1, ?3, ?4, ?5)
                     ON CONFLICT(agent_id) DO UPDATE SET
                        incarnation = excluded.incarnation,
                        revision = CASE
                            WHEN incarnation <> excluded.incarnation THEN 1
                            WHEN model_id IS NOT excluded.model_id THEN revision + 1
                            ELSE revision
                        END,
                        model_id = excluded.model_id,
                        thinking_revision = CASE
                            WHEN incarnation <> excluded.incarnation THEN excluded.thinking_revision
                            WHEN thinking_level IS NOT excluded.thinking_level THEN thinking_revision + 1
                            ELSE thinking_revision
                        END,
                        thinking_level = excluded.thinking_level
                     WHERE incarnation <> excluded.incarnation
                        OR model_id IS NOT excluded.model_id
                        OR thinking_level IS NOT excluded.thinking_level",
                    params![
                        agent_id,
                        identity.incarnation,
                        next_model,
                        init_thinking_rev,
                        next_thinking,
                    ],
                )?;
                Ok(true)
            })
        })
        .await
        .context("join ACP model request write")?
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectiveModelRequest {
    revision: i64,
    pub(crate) model: Option<String>,
    source: AcpModelSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectiveThinkingRequest {
    revision: i64,
    model: Option<String>,
    pub(crate) thinking_level: Option<String>,
    pub(crate) source: AcpModelSource,
}

impl ModelRequest {
    pub(crate) fn resolve(self, profile: Option<String>) -> EffectiveModelRequest {
        self.resolve_model(profile)
    }

    pub(crate) fn resolve_model(&self, profile: Option<String>) -> EffectiveModelRequest {
        let source = if self.model.is_some() {
            AcpModelSource::Agent
        } else if profile.is_some() {
            AcpModelSource::Profile
        } else {
            AcpModelSource::Harness
        };
        EffectiveModelRequest {
            revision: self.revision,
            model: self.model.clone().or(profile),
            source,
        }
    }

    pub(crate) fn resolve_thinking(
        &self,
        profile: Option<String>,
        effective_model: Option<String>,
    ) -> EffectiveThinkingRequest {
        let source = if self.thinking_level.is_some() {
            AcpModelSource::Agent
        } else if profile.is_some() {
            AcpModelSource::Profile
        } else {
            AcpModelSource::Harness
        };
        EffectiveThinkingRequest {
            revision: self.thinking_revision,
            model: effective_model,
            thinking_level: self.thinking_level.clone().or(profile),
            source,
        }
    }
}

pub(crate) struct LiveAcpModel {
    pub(crate) choices: Vec<AcpModelChoice>,
    pub(crate) current_model: Option<String>,
    pub(crate) attempt: Option<ModelAttempt>,
    pub(crate) has_thinking_advertisement: bool,
    pub(crate) thinking_choices: Vec<AcpThinkingChoice>,
    pub(crate) current_thinking_level: Option<String>,
    pub(crate) thinking_attempt: Option<ThinkingAttempt>,
}

pub(crate) type ModelAttempt = (EffectiveModelRequest, AcpModelAttempt, Option<String>);
pub(crate) type ThinkingAttempt = (EffectiveThinkingRequest, AcpModelAttempt, Option<String>);

pub(crate) fn build_model_view(
    driver: &AgentExecutionDriver,
    last_confirmed: LastConfirmedAcpState,
    config: &crate::config::AcpConfigFile,
    request: ModelRequest,
    live: Option<&LiveAcpModel>,
    cached_choices: Option<CachedAcpProfileChoices>,
) -> AcpModelView {
    let profile_cfg = driver
        .harness_profile
        .as_ref()
        .or(config.default_harness_profile.as_ref())
        .and_then(|name| config.profile(name));
    let profile_model = profile_cfg.and_then(|profile| profile.model.clone());
    let profile_thinking = profile_cfg.and_then(|profile| profile.thinking_level.clone());
    let model_request = request.resolve_model(profile_model);
    let thinking_request = request.resolve_thinking(profile_thinking, model_request.model.clone());
    let matching_attempt = live
        .and_then(|live| live.attempt.as_ref())
        .filter(|(attempted, _, _)| attempted == &model_request);
    let matching_thinking_attempt = live
        .and_then(|live| live.thinking_attempt.as_ref())
        .filter(|(attempted, _, _)| attempted == &thinking_request);

    let target_model_for_cache = model_request
        .model
        .as_deref()
        .or(last_confirmed.model.as_deref());
    let (choices, thinking_choices, choices_source) = if let Some(live) = live {
        // Live session is authoritative: an explicit empty live list must not
        // fall back to cached choices and resurrect revoked options.
        let source = (!live.choices.is_empty() || !live.thinking_choices.is_empty())
            .then_some(AcpModelChoicesSource::Live);
        (live.choices.clone(), live.thinking_choices.clone(), source)
    } else if let Some(cached) = cached_choices {
        let thinking = cached
            .thinking
            .choices_for_model(target_model_for_cache)
            .to_vec();
        let source = (!cached.models.is_empty() || !thinking.is_empty())
            .then_some(AcpModelChoicesSource::Cached);
        (cached.models, thinking, source)
    } else {
        (Vec::new(), Vec::new(), None)
    };

    let current_thinking_level = live.and_then(|live| live.current_thinking_level.clone());
    let last_confirmed_thinking_level = last_confirmed.thinking_level;
    let thinking_source = if thinking_request.thinking_level.is_some()
        || !thinking_choices.is_empty()
        || current_thinking_level.is_some()
        || last_confirmed_thinking_level.is_some()
    {
        Some(thinking_request.source)
    } else {
        None
    };

    AcpModelView {
        attempt: model_request
            .model
            .as_ref()
            .map(|_| matching_attempt.map_or(AcpModelAttempt::Pending, |(_, attempt, _)| *attempt)),
        failure: matching_attempt.and_then(|(_, _, failure)| failure.clone()),
        requested_model: model_request.model,
        source: model_request.source,
        choices,
        choices_source,
        can_refresh_choices: true,
        current_model: live.and_then(|live| live.current_model.clone()),
        last_confirmed_model: last_confirmed.model,
        thinking_attempt: thinking_request.thinking_level.as_ref().map(|_| {
            matching_thinking_attempt.map_or(AcpModelAttempt::Pending, |(_, attempt, _)| *attempt)
        }),
        thinking_failure: matching_thinking_attempt.and_then(|(_, _, failure)| failure.clone()),
        requested_thinking_level: thinking_request.thinking_level,
        thinking_source,
        thinking_choices,
        current_thinking_level,
        last_confirmed_thinking_level,
    }
}

pub(crate) fn project_model(
    state: &mut AgentState,
    config: &crate::config::AcpConfigFile,
    request: ModelRequest,
    live: Option<&LiveAcpModel>,
    cached_choices: Option<CachedAcpProfileChoices>,
) {
    let last_confirmed = LastConfirmedAcpState::from_session(state.acp_session_state.as_deref());
    state.acp_model = Some(Box::new(build_model_view(
        &state.execution_driver,
        last_confirmed,
        config,
        request,
        live,
        cached_choices,
    )));
}

impl RuntimeHandle {
    pub(crate) fn acp_model_cache_key_for_state(
        &self,
        state: &AgentState,
    ) -> Option<AcpModelCacheKey> {
        let config = self.inner.config_snapshot.load();
        let agent_home = self.agent_home();
        let (root, access) = state_execution_root_and_access(state, Some(agent_home.as_path()));
        resolve_acp_model_cache_key(&state.execution_driver, &config.acp, root, access)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn set_acp_live_model_for_test(
        &self,
        current_model: Option<String>,
        choices: Vec<AcpModelChoice>,
    ) {
        let mut live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *live = Some(LiveAcpModel {
            current_model,
            choices,
            attempt: None,
            has_thinking_advertisement: false,
            thinking_choices: Vec::new(),
            current_thinking_level: None,
            thinking_attempt: None,
        });
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn set_acp_live_model_and_thinking_for_test(
        &self,
        current_model: Option<String>,
        choices: Vec<AcpModelChoice>,
        current_thinking_level: Option<String>,
        thinking_choices: Vec<AcpThinkingChoice>,
    ) {
        let mut live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *live = Some(LiveAcpModel {
            current_model,
            choices,
            attempt: None,
            has_thinking_advertisement: true,
            thinking_choices,
            current_thinking_level,
            thinking_attempt: None,
        });
    }

    pub(crate) fn live_acp_thinking_choices_for_model(
        &self,
        model_id: &str,
    ) -> Option<Vec<AcpThinkingChoice>> {
        let live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        live.as_ref()
            .filter(|live| {
                live.has_thinking_advertisement && live.current_model.as_deref() == Some(model_id)
            })
            .map(|live| live.thinking_choices.clone())
    }

    pub(crate) fn live_acp_model_view(
        &self,
        driver: &AgentExecutionDriver,
        last_confirmed: LastConfirmedAcpState,
        request: ModelRequest,
        cached_choices: Option<CachedAcpProfileChoices>,
    ) -> AcpModelView {
        let live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        build_model_view(
            driver,
            last_confirmed,
            &self.inner.config_snapshot.load().acp,
            request,
            live.as_ref(),
            cached_choices,
        )
    }

    pub(crate) async fn project_acp_model(&self, state: &mut AgentState) -> Result<()> {
        if !state.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(state);
            let (request, cached_choices) = self
                .runtime_db()
                .acp_model_request_and_cache(&state.id, self.instance_incarnation(), cache_key)
                .await?;
            self.project_acp_model_with_request(state, request, cached_choices);
        }
        Ok(())
    }

    pub(crate) fn project_acp_model_with_request(
        &self,
        state: &mut AgentState,
        request: ModelRequest,
        cached_choices: Option<CachedAcpProfileChoices>,
    ) {
        let live = self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        project_model(
            state,
            &self.inner.config_snapshot.load().acp,
            request,
            live.as_ref(),
            cached_choices,
        );
    }
}
