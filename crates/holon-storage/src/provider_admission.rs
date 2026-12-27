//! Durable provider availability and probe leases.

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use crate::migrations::timestamp;

pub const SHARED_THROTTLE_WINDOW: Duration = Duration::minutes(15);

/// Uncapped contribution of a server hint, including deterministic padding.
/// The audit trail uses the same computation as the admission writer.
pub fn padded_server_deadline(
    scope: &ProviderAdmissionScope,
    now: DateTime<Utc>,
    until: DateTime<Utc>,
) -> DateTime<Utc> {
    if until - now <= Duration::seconds(30) {
        return until;
    }
    let hash = Sha256::digest(scope.key().as_bytes());
    let jitter_ms = u16::from_le_bytes([hash[0], hash[1]]) % 3_001;
    until
        .checked_add_signed(Duration::milliseconds(30_000 + i64::from(jitter_ms)))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// Bound the server contribution, not a local hard-quota backoff or probe.
fn bound_throttle(
    policy: ProviderCooldownPolicy,
    failed: DateTime<Utc>,
    key: &str,
    failures: i64,
    server: &mut Option<DateTime<Utc>>,
    retry: &mut Option<DateTime<Utc>>,
) {
    if !matches!(
        policy,
        ProviderCooldownPolicy::TransientQuota | ProviderCooldownPolicy::HardQuota
    ) {
        return;
    }
    let cap = failed + SHARED_THROTTLE_WINDOW;
    if let Some(raw) = *server {
        *server = Some(raw.min(cap));
        if let Some(next) = retry {
            *next = (*next).min(cap.max(failed + policy.delay(failures, key)));
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Quota,
    Transport,
    RouteThrottle,
    Candidate,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ProviderAdmissionScope {
    kind: ScopeKind,
    key: String,
}

impl ProviderAdmissionScope {
    /// Use the serialized quota incident key supplied by the provider adapter.
    pub fn quota_key(key: String) -> Self {
        Self {
            kind: ScopeKind::Quota,
            key,
        }
    }

    pub fn kind(&self) -> ScopeKind {
        self.kind
    }

    /// Hash configured path identity, never a diagnostic URL or error message.
    pub fn transport(namespace: &str, configured_identity: &str) -> Result<Self> {
        Self::configured(ScopeKind::Transport, namespace, configured_identity)
    }

    pub fn route_throttle(configured_identity: &str) -> Result<Self> {
        Self::configured(
            ScopeKind::RouteThrottle,
            "route_throttle",
            configured_identity,
        )
    }

    pub fn candidate(configured_identity: &str) -> Result<Self> {
        Self::configured(ScopeKind::Candidate, "candidate", configured_identity)
    }

    fn configured(kind: ScopeKind, namespace: &str, configured_identity: &str) -> Result<Self> {
        ensure!(
            !namespace.trim().is_empty() && !configured_identity.trim().is_empty(),
            "provider scope requires a namespace and configured identity"
        );
        let mut hash = Sha256::new();
        hash.update(namespace.trim().as_bytes());
        hash.update([0]);
        hash.update(configured_identity.trim().as_bytes());
        Ok(Self {
            kind,
            key: format!("sha256:{:x}", hash.finalize()),
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    fn table(&self) -> &'static str {
        match self.kind {
            ScopeKind::Quota => "provider_quota_incidents",
            ScopeKind::Transport => "provider_transport_incidents",
            ScopeKind::RouteThrottle => "provider_route_throttle_incidents",
            ScopeKind::Candidate => "provider_candidate_incidents",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderCooldownPolicy {
    TransientQuota,
    HardQuota,
    PaymentRequired,
    Credential,
    Contract,
    Transport,
}

impl ProviderCooldownPolicy {
    fn failure_kind(self) -> &'static str {
        match self {
            Self::TransientQuota | Self::HardQuota => "rate_limited",
            Self::PaymentRequired => "payment_required",
            Self::Credential => "auth_error",
            Self::Contract => "contract_error",
            Self::Transport => "transport",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::TransientQuota => "transient_quota",
            Self::HardQuota => "hard_quota",
            Self::PaymentRequired => "payment_required",
            Self::Credential => "credential",
            Self::Contract => "contract",
            Self::Transport => "transport",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "transient_quota" => Ok(Self::TransientQuota),
            "hard_quota" => Ok(Self::HardQuota),
            "payment_required" => Ok(Self::PaymentRequired),
            "credential" => Ok(Self::Credential),
            "contract" => Ok(Self::Contract),
            "transport" => Ok(Self::Transport),
            _ => anyhow::bail!("invalid persisted provider cooldown policy"),
        }
    }

    pub fn delay(self, failures: i64, key: &str) -> Duration {
        let exponent = failures.saturating_sub(1).clamp(0, 31) as u32;
        let (base_ms, cap_ms, jitter_percent) = match self {
            Self::TransientQuota => (250_i64.saturating_mul(1_i64 << exponent), 30_000, 0),
            Self::HardQuota | Self::PaymentRequired | Self::Credential | Self::Contract => (
                900_000_i64.saturating_mul(1_i64 << exponent),
                21_600_000,
                10,
            ),
            Self::Transport => (
                match failures {
                    0 | 1 => 10_000,
                    2 => 30_000,
                    3 => 120_000,
                    _ => 300_000,
                },
                300_000,
                20,
            ),
        };
        let base_ms = base_ms.min(cap_ms);
        let jitter_cap = (base_ms * jitter_percent / 100).min(cap_ms - base_ms);
        let hash = Sha256::digest(format!("{key}:{failures}").as_bytes());
        let seed = u64::from_le_bytes(hash[..8].try_into().expect("eight hash bytes"));
        let jitter = seed % (jitter_cap as u64 + 1);
        Duration::milliseconds(base_ms + jitter as i64)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProviderAdmissionBlocked {
    pub scope: ProviderAdmissionScope,
    pub not_before: DateTime<Utc>,
    pub transient: Option<TransientCopy>,
}

/// Opaque evidence for a queue copy, not permission to probe.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransientCopy {
    scope: String,
    generation: String,
    revision: i64,
    pub deadline: DateTime<Utc>,
}

/// One per runtime, shared by its readers and writer. The generation does
/// not change when a probe is reserved and released without dispatching.
#[derive(Default)]
pub struct ProviderBackoffs {
    local: std::sync::Mutex<std::collections::BTreeMap<ProviderAdmissionScope, TransientCopy>>,
}

impl TransientCopy {
    /// Validate the exact source under the parking writer's transaction.
    pub fn matches(&self, connection: &Connection, scope: &ProviderAdmissionScope) -> Result<bool> {
        Ok(self.scope == repair_key(scope)
            && read_state(connection, scope)?
                .and_then(|state| state.transient)
                .as_ref()
                == Some(self))
    }
}

/// Safe shared-failure metadata, never an upstream error or request dump.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ProviderCooldownCause {
    pub failure_kind: String,
    pub http_status: Option<u16>,
    pub occurred_at: DateTime<Utc>,
    pub server_not_before: Option<DateTime<Utc>>,
    pub incident_id: Option<String>,
    pub details_available: bool,
}

#[derive(Debug)]
struct ScopeLease {
    scope: ProviderAdmissionScope,
    revision: i64,
    probe_token: Option<String>,
}

/// Opaque, non-cloneable reservation; it is not permission to replay a request.
#[derive(Debug)]
pub struct ProviderAdmissionLease {
    scopes: Vec<ScopeLease>,
}

impl ProviderAdmissionLease {
    /// Scope membership and probe status for durable dispatch accounting.
    pub fn scopes(&self) -> impl Iterator<Item = (&ProviderAdmissionScope, bool)> + '_ {
        self.scopes
            .iter()
            .map(|lease| (&lease.scope, lease.probe_token.is_some()))
    }

    pub fn is_probe(&self) -> bool {
        self.scopes.iter().any(|scope| scope.probe_token.is_some())
    }
}

#[derive(Debug)]
pub enum ProviderAdmissionReservation {
    Granted(ProviderAdmissionLease),
    Blocked(ProviderAdmissionBlocked),
}

struct ScopeState {
    revision: i64,
    transient: Option<TransientCopy>,
    failures: i64,
    legacy_deadlines: Vec<DeadlineRepair>,
    next_retry_at: Option<DateTime<Utc>>,
    server_not_before: Option<DateTime<Utc>>,
    probe_token: Option<String>,
    probe_lease_until: Option<DateTime<Utc>>,
    resolved: bool,
    policy: Option<ProviderCooldownPolicy>,
}

impl ScopeState {
    fn apply_local(
        &mut self,
        scope: &ProviderAdmissionScope,
        backoffs: &ProviderBackoffs,
    ) -> Result<()> {
        if let Some(copy) = &self.transient {
            let local = backoffs
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("provider backoff poisoned"))?;
            self.next_retry_at = local
                .get(scope)
                .filter(|entry| entry.generation == copy.generation)
                .map(|entry| entry.deadline);
        }
        Ok(())
    }

    fn blocked_until_with_policy(
        &self,
        now: DateTime<Utc>,
        allow_policy_probe: bool,
    ) -> Option<DateTime<Utc>> {
        if self.resolved {
            return None;
        }
        self.next_retry_at
            .filter(|_| {
                !allow_policy_probe
                    || matches!(
                        self.policy,
                        Some(
                            ProviderCooldownPolicy::PaymentRequired
                                | ProviderCooldownPolicy::Credential
                                | ProviderCooldownPolicy::Contract
                        )
                    )
            })
            .into_iter()
            .chain(self.server_not_before)
            .chain(self.probe_lease_until)
            .filter(|deadline| *deadline > now)
            .max()
    }

    fn matches(&self, lease: &ScopeLease, now: DateTime<Utc>) -> bool {
        self.revision == lease.revision
            && self.probe_token == lease.probe_token
            && match lease.probe_token {
                Some(_) => self.probe_lease_until.is_some_and(|until| until > now),
                None => self.resolved,
            }
    }
}

type DeadlineRepair = (DateTime<Utc>, DateTime<Utc>);

fn repair_key(scope: &ProviderAdmissionScope) -> String {
    format!(
        "provider:legacy_throttle:v1:{}:{:x}",
        scope.table(),
        Sha256::digest(scope.key().as_bytes())
    )
}

// A scope can have one unbounded incident at upgrade. Preserve only its two
// deadline copies, never the identity or request, before a probe overwrites it.
fn archive_legacy_deadlines(
    tx: &Transaction<'_>,
    scope: &ProviderAdmissionScope,
    state: &ScopeState,
    now: DateTime<Utc>,
) -> Result<()> {
    if !state.legacy_deadlines.is_empty() {
        tx.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3) ON CONFLICT(key) DO NOTHING",
            params![
                repair_key(scope),
                serde_json::to_string(&state.legacy_deadlines)?,
                timestamp(now)
            ],
        )?;
    }
    Ok(())
}

/// Resolve exact copies from live evidence or from a probe that ran before
/// this agent started. A new, bounded incident must not hide the old copies.
pub fn legacy_throttle_repairs(
    connection: &Connection,
    scope: &ProviderAdmissionScope,
) -> Result<Vec<DeadlineRepair>> {
    if let Some(state) = read_state(connection, scope)? {
        if !state.legacy_deadlines.is_empty() {
            return Ok(state.legacy_deadlines);
        }
    }
    let archived: Option<String> = connection
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key = ?1",
            [repair_key(scope)],
            |row| row.get(0),
        )
        .optional()?;
    match archived {
        Some(value) => Ok(serde_json::from_str(&value)?),
        None => Ok(Vec::new()),
    }
}

fn read_state(
    connection: &Connection,
    scope: &ProviderAdmissionScope,
) -> Result<Option<ScopeState>> {
    let raw = connection
        .query_row(
            &format!(
                "SELECT revision, consecutive_failures, next_retry_at, server_not_before,
                        probe_token, probe_lease_until, resolved_at IS NOT NULL, cooldown_policy, last_failed_at,
                        incident_id, last_failure_kind
                 FROM {} WHERE identity_key = ?1",
                scope.table()
            ),
            [scope.key()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            },
        )
        .optional()?;
    raw.map(
        |(
            revision,
            failures,
            next,
            server,
            token,
            lease,
            resolved,
            policy,
            failed,
            incident,
            kind,
        )| {
            let parse = |value: Option<String>| -> Result<Option<DateTime<Utc>>> {
                value
                    .map(|value| {
                        DateTime::parse_from_rfc3339(&value)
                            .map(|value| value.with_timezone(&Utc))
                            .context("invalid persisted provider admission deadline")
                    })
                    .transpose()
            };
            ensure!(
                token.is_some() == lease.is_some(),
                "incomplete persisted provider probe lease"
            );
            let policy = policy
                .map(|value| ProviderCooldownPolicy::parse(&value))
                .transpose()?;
            let mut next_retry_at = parse(next)?;
            let mut server_not_before = parse(server)?;
            let (old_retry, old_server) = (next_retry_at, server_not_before);
            let failed = parse(failed)?;
            if let (Some(policy), Some(failed)) = (policy, failed) {
                bound_throttle(
                    policy,
                    failed,
                    scope.key(),
                    failures,
                    &mut server_not_before,
                    &mut next_retry_at,
                );
            }
            // Policy probes could park on the raw server floor rather than
            // the padded retry time. Keep their respective bounded floors.
            let mut legacy_deadlines = Vec::new();
            if !resolved {
                for (old, effective) in [
                    old_retry.zip(next_retry_at),
                    old_server.zip(server_not_before),
                ]
                .into_iter()
                .flatten()
                {
                    if old > effective {
                        legacy_deadlines.push((old, effective));
                    }
                }
            }
            // Only split exact products of the known writer. Unexplained
            // inherited floors and incomplete legacy rows stay conservative.
            let transient = match (policy, failed, next_retry_at) {
                (
                    Some(
                        policy @ (ProviderCooldownPolicy::TransientQuota
                        | ProviderCooldownPolicy::Transport),
                    ),
                    Some(failed),
                    Some(deadline),
                ) if !resolved
                    && failures > 0
                    && !incident.is_empty()
                    && kind.as_deref() == Some(policy.failure_kind())
                    && matches!(
                        (scope.kind(), policy),
                        (ScopeKind::Transport, ProviderCooldownPolicy::Transport)
                            | (
                                ScopeKind::Quota | ScopeKind::RouteThrottle,
                                ProviderCooldownPolicy::TransientQuota
                            )
                    ) =>
                {
                    let local = failed.checked_add_signed(policy.delay(failures, scope.key()));
                    let mut padded = server_not_before
                        .map(|until| padded_server_deadline(scope, failed, until))
                        .unwrap_or(failed);
                    if policy == ProviderCooldownPolicy::TransientQuota {
                        padded = padded.min(failed + SHARED_THROTTLE_WINDOW);
                    }
                    (local.map(|value| value.max(padded)) == Some(deadline)).then(|| {
                        TransientCopy {
                            scope: repair_key(scope),
                            generation: format!(
                                "{incident}:{failures}:{}:{}",
                                failed.timestamp_millis(),
                                policy.as_str()
                            ),
                            revision,
                            deadline,
                        }
                    })
                }
                _ => None,
            };
            Ok(ScopeState {
                revision,
                transient,
                failures,
                legacy_deadlines,
                next_retry_at,
                server_not_before,
                probe_token: token,
                probe_lease_until: parse(lease)?,
                resolved,
                policy,
            })
        },
    )
    .transpose()
}

pub fn blocked_with_policy(
    connection: &Connection,
    scopes: &[ProviderAdmissionScope],
    now: DateTime<Utc>,
    allow_policy_probe: bool,
) -> Result<Option<ProviderAdmissionBlocked>> {
    blocked_with_backoffs(connection, scopes, now, allow_policy_probe, None)
}

pub fn blocked_with_backoffs(
    connection: &Connection,
    scopes: &[ProviderAdmissionScope],
    now: DateTime<Utc>,
    allow_policy_probe: bool,
    backoffs: Option<&ProviderBackoffs>,
) -> Result<Option<ProviderAdmissionBlocked>> {
    let mut result: Option<ProviderAdmissionBlocked> = None;
    for scope in scopes {
        let Some(mut state) = read_state(connection, scope)? else {
            continue;
        };
        if let Some(backoffs) = backoffs {
            state.apply_local(scope, backoffs)?;
        }
        if let Some(until) = state.blocked_until_with_policy(now, allow_policy_probe) {
            if result
                .as_ref()
                .is_none_or(|current| until > current.not_before)
            {
                result = Some(ProviderAdmissionBlocked {
                    scope: scope.clone(),
                    not_before: until,
                    transient: state.transient.filter(|copy| {
                        !allow_policy_probe
                            && copy.deadline == until
                            && state.next_retry_at == Some(until)
                    }),
                });
            }
        }
    }
    Ok(result)
}

pub fn reserve_admission(
    tx: &Transaction<'_>,
    scopes: &[ProviderAdmissionScope],
    now: DateTime<Utc>,
    lease_duration: Duration,
    allow_policy_probe: bool,
) -> Result<ProviderAdmissionReservation> {
    reserve_admission_with_backoffs(tx, scopes, now, lease_duration, allow_policy_probe, None)
}

pub fn reserve_admission_with_backoffs(
    tx: &Transaction<'_>,
    scopes: &[ProviderAdmissionScope],
    now: DateTime<Utc>,
    lease_duration: Duration,
    allow_policy_probe: bool,
    backoffs: Option<&ProviderBackoffs>,
) -> Result<ProviderAdmissionReservation> {
    ensure!(!scopes.is_empty(), "provider admission requires a scope");
    ensure!(
        lease_duration > Duration::zero(),
        "probe lease must be positive"
    );
    let until = now
        .checked_add_signed(lease_duration)
        .context("probe lease overflow")?;
    let mut scopes = scopes.to_vec();
    scopes.sort();
    scopes.dedup();
    if let Some(blocked) = blocked_with_backoffs(tx, &scopes, now, allow_policy_probe, backoffs)? {
        return Ok(ProviderAdmissionReservation::Blocked(blocked));
    }
    let mut leases = Vec::with_capacity(scopes.len());
    for scope in &scopes {
        tx.execute(
            &format!(
                "INSERT OR IGNORE INTO {} (
                    identity_key, incident_id, revision, consecutive_failures,
                    opened_at, last_failed_at, resolved_at
                 ) VALUES (?1, ?2, 1, 0, ?3, ?3, ?3)",
                scope.table()
            ),
            params![
                scope.key(),
                uuid::Uuid::new_v4().to_string(),
                timestamp(now)
            ],
        )?;
        let state = read_state(tx, scope)?.context("provider admission row missing")?;
        let probe_token = (!state.resolved).then(|| uuid::Uuid::new_v4().to_string());
        let revision = if let Some(token) = &probe_token {
            tx.execute(
                &format!(
                    "UPDATE {} SET revision = revision + 1,
                        probe_token = ?2, probe_lease_until = ?3
                     WHERE identity_key = ?1",
                    scope.table()
                ),
                params![scope.key(), token, timestamp(until)],
            )?;
            state.revision + 1
        } else {
            state.revision
        };
        leases.push(ScopeLease {
            scope: scope.clone(),
            revision,
            probe_token,
        });
    }
    Ok(ProviderAdmissionReservation::Granted(
        ProviderAdmissionLease { scopes: leases },
    ))
}

pub fn lease_is_valid(
    connection: &Connection,
    lease: &ProviderAdmissionLease,
    now: DateTime<Utc>,
) -> Result<bool> {
    for scope in &lease.scopes {
        if !read_state(connection, &scope.scope)?.is_some_and(|state| state.matches(scope, now)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Preview whether a reservation would claim a probe after the deadline check.
pub fn has_unresolved_scope(
    connection: &Connection,
    scopes: &[ProviderAdmissionScope],
) -> Result<bool> {
    scopes
        .iter()
        .try_fold(false, |found, scope| -> Result<bool> {
            Ok(found || read_state(connection, scope)?.is_some_and(|state| !state.resolved))
        })
}

pub fn cooldown_cause(
    connection: &Connection,
    scope: &ProviderAdmissionScope,
) -> Result<Option<ProviderCooldownCause>> {
    let row = connection
        .query_row(
            &format!(
                "SELECT cause_json, last_failure_kind, last_failed_at,
                    server_not_before, incident_id
             FROM {} WHERE identity_key = ?1 AND resolved_at IS NULL",
                scope.table()
            ),
            [scope.key()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((cause, kind, failed, server, incident)) = row else {
        return Ok(None);
    };
    let parse = |value: &str| -> Result<DateTime<Utc>> {
        Ok(DateTime::parse_from_rfc3339(value)?.with_timezone(&Utc))
    };
    let mut cause = match cause {
        Some(cause) => serde_json::from_str::<ProviderCooldownCause>(&cause)?,
        None => ProviderCooldownCause {
            failure_kind: kind.unwrap_or_else(|| "unknown".into()),
            http_status: None,
            occurred_at: parse(&failed)?,
            server_not_before: server.as_deref().map(parse).transpose()?,
            incident_id: None,
            details_available: false,
        },
    };
    cause.server_not_before =
        read_state(connection, scope)?.and_then(|state| state.server_not_before);
    // Incident identity is local and opaque; diagnostic URLs and raw
    // provider-supplied strings cannot cross the shared-agent boundary.
    cause.incident_id = uuid::Uuid::parse_str(&incident)
        .ok()
        .map(|id| id.to_string());
    if !matches!(
        cause.failure_kind.as_str(),
        "connection"
            | "timeout"
            | "rate_limited"
            | "server_error"
            | "transport"
            | "payment_required"
            | "auth_error"
            | "contract_error"
    ) {
        cause.failure_kind = "unknown".into();
        cause.details_available = false;
    }
    Ok(Some(cause))
}

pub fn record_success(
    tx: &Transaction<'_>,
    lease: &ProviderAdmissionLease,
    now: DateTime<Utc>,
) -> Result<usize> {
    let mut resolved = 0;
    for scope in &lease.scopes {
        let Some(state) = read_state(tx, &scope.scope)?
            .filter(|state| !state.resolved && state.matches(scope, now))
        else {
            continue;
        };
        archive_legacy_deadlines(tx, &scope.scope, &state, now)?;
        resolved += tx.execute(
            &format!(
                "UPDATE {} SET revision = revision + 1, consecutive_failures = 0,
                    next_retry_at = NULL, server_not_before = NULL, cooldown_policy = NULL,
                    resolved_at = ?2,
                    probe_token = NULL, probe_lease_until = NULL WHERE identity_key = ?1",
                scope.scope.table()
            ),
            params![scope.scope.key(), timestamp(now)],
        )?;
    }
    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
pub fn record_failure(
    tx: &Transaction<'_>,
    lease: &ProviderAdmissionLease,
    failed_scope: &ProviderAdmissionScope,
    policy: ProviderCooldownPolicy,
    now: DateTime<Utc>,
    server_not_before: Option<DateTime<Utc>>,
    model_ref: &str,
    cause: Option<&ProviderCooldownCause>,
) -> Result<bool> {
    record_failure_with_backoffs(
        tx,
        lease,
        failed_scope,
        policy,
        now,
        server_not_before,
        model_ref,
        cause,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn record_failure_with_backoffs(
    tx: &Transaction<'_>,
    lease: &ProviderAdmissionLease,
    failed_scope: &ProviderAdmissionScope,
    policy: ProviderCooldownPolicy,
    now: DateTime<Utc>,
    server_not_before: Option<DateTime<Utc>>,
    model_ref: &str,
    cause: Option<&ProviderCooldownCause>,
    backoffs: Option<&ProviderBackoffs>,
) -> Result<bool> {
    ensure!(
        matches!(
            (failed_scope.kind, policy),
            (ScopeKind::Transport, ProviderCooldownPolicy::Transport)
                | (
                    ScopeKind::Candidate,
                    ProviderCooldownPolicy::PaymentRequired
                )
                | (ScopeKind::Candidate, ProviderCooldownPolicy::Contract)
                | (
                    ScopeKind::Quota | ScopeKind::RouteThrottle,
                    ProviderCooldownPolicy::Credential
                )
                | (
                    ScopeKind::Quota | ScopeKind::RouteThrottle,
                    ProviderCooldownPolicy::TransientQuota | ProviderCooldownPolicy::HardQuota
                )
        ),
        "provider cooldown policy does not match its scope"
    );
    let scope = lease
        .scopes
        .iter()
        .find(|scope| scope.scope == *failed_scope)
        .context("failed scope was not admitted")?;
    let mut state = read_state(tx, failed_scope)?.context("provider admission row missing")?;
    if let Some(backoffs) = backoffs {
        state.apply_local(failed_scope, backoffs)?;
    }
    if !state.matches(scope, now) {
        release_probes(tx, lease, Some(failed_scope))?;
        return Ok(false);
    }
    archive_legacy_deadlines(tx, failed_scope, &state, now)?;
    let failures = if state.resolved {
        1
    } else {
        state.failures.saturating_add(1)
    };
    let policy = if !state.resolved && state.policy == Some(ProviderCooldownPolicy::HardQuota) {
        ProviderCooldownPolicy::HardQuota
    } else {
        policy
    };
    let throttle = matches!(
        policy,
        ProviderCooldownPolicy::TransientQuota | ProviderCooldownPolicy::HardQuota
    );
    let mut server = server_not_before
        .filter(|until| *until > now && (throttle || *until - now <= Duration::days(35)))
        .max(state.server_not_before);
    bound_throttle(
        policy,
        now,
        failed_scope.key(),
        failures,
        &mut server,
        &mut None,
    );
    let local_deadline = now
        .checked_add_signed(policy.delay(failures, failed_scope.key()))
        .context("provider cooldown deadline overflow")?;
    let server_deadline = server
        .map(|until| padded_server_deadline(failed_scope, now, until))
        .unwrap_or(now);
    let deadline = local_deadline
        .max(state.next_retry_at.unwrap_or(now))
        .max(if throttle {
            server_deadline.min(now + SHARED_THROTTLE_WINDOW)
        } else {
            server_deadline
        });
    tx.execute(
        &format!(
            "UPDATE {} SET revision = revision + 1, consecutive_failures = ?2,
                next_retry_at = ?3, server_not_before = ?4, last_failure_kind = ?5,
                last_model_ref = ?6, last_failed_at = ?7, resolved_at = NULL,
                opened_at = CASE WHEN resolved_at IS NOT NULL THEN ?7 ELSE opened_at END,
                incident_id = CASE WHEN resolved_at IS NOT NULL THEN ?8 ELSE incident_id END,
                probe_token = NULL, probe_lease_until = NULL, cooldown_policy = ?9,
                cause_json = ?10
             WHERE identity_key = ?1",
            failed_scope.table()
        ),
        params![
            failed_scope.key(),
            failures,
            timestamp(deadline),
            server.map(timestamp),
            policy.failure_kind(),
            model_ref,
            timestamp(now),
            uuid::Uuid::new_v4().to_string(),
            policy.as_str(),
            cause.map(serde_json::to_string).transpose()?,
        ],
    )?;
    release_probes(tx, lease, Some(failed_scope))?;
    if let Some(backoffs) = backoffs {
        if let Some(copy) = read_state(tx, failed_scope)?.and_then(|state| state.transient) {
            // Publish before commit under the serialized writer. The incident
            // generation fences readers of earlier or rolled-back snapshots.
            let mut local = backoffs
                .local
                .lock()
                .map_err(|_| anyhow::anyhow!("provider backoff poisoned"))?;
            local.retain(|_, entry| entry.deadline > now);
            local.insert(failed_scope.clone(), copy);
        }
    }
    Ok(true)
}

/// Release probe claims for work that did not dispatch.
pub fn release(tx: &Transaction<'_>, lease: &ProviderAdmissionLease) -> Result<()> {
    release_probes(tx, lease, None)
}

fn release_probes(
    tx: &Transaction<'_>,
    lease: &ProviderAdmissionLease,
    except: Option<&ProviderAdmissionScope>,
) -> Result<()> {
    for scope in &lease.scopes {
        if except == Some(&scope.scope) || scope.probe_token.is_none() {
            continue;
        }
        tx.execute(
            &format!(
                "UPDATE {} SET revision = revision + 1, probe_token = NULL, probe_lease_until = NULL
                 WHERE identity_key = ?1 AND revision = ?2 AND probe_token = ?3",
                scope.scope.table()
            ),
            params![scope.scope.key(), scope.revision, scope.probe_token],
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderQuotaIncident {
    pub identity_key: String,
    pub incident_id: String,
    pub revision: i64,
    pub consecutive_failures: i64,
    pub next_retry_at: Option<String>,
    pub last_failure_kind: Option<String>,
    pub last_model_ref: Option<String>,
    pub opened_at: String,
    pub last_failed_at: String,
    pub resolved_at: Option<String>,
    pub collateral_denials: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyQuotaIncidentRekey {
    NotFound,
    SkippedResolved,
    Migrated,
    MissingModel,
    ModelMismatch,
    TargetConflict,
}

fn record_legacy_rekey_diagnostic(
    tx: &Transaction<'_>,
    legacy_key: &str,
    last_model_ref: Option<&str>,
    reason: &str,
    now: &str,
) -> Result<()> {
    let hash = format!("{:x}", Sha256::digest(legacy_key.as_bytes()));
    tx.execute(
        "INSERT INTO provider_quota_incident_migration_diagnostics
           (diagnostic_id, legacy_identity_hash, last_model_ref, reason, guidance, created_at)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6
         WHERE NOT EXISTS (
           SELECT 1 FROM provider_quota_incident_migration_diagnostics
           WHERE legacy_identity_hash = ?2
             AND last_model_ref IS ?3
             AND reason = ?4
         )",
        params![
            uuid::Uuid::new_v4().to_string(),
            hash,
            last_model_ref,
            reason,
            "Inspect the diagnostic and remove the legacy incident only after confirming the provider/model scope.",
            now,
        ],
    )?;
    Ok(())
}

/// Move one pre-v2 coarse incident to its model-scoped key without losing
/// evidence. The caller supplies the currently available model reference;
/// mismatches fail closed so an obsolete model can never be guessed.
pub fn rekey_legacy_quota_incident(
    tx: &Transaction<'_>,
    legacy_key: &str,
    target_key: &str,
    available_model_ref: &str,
    now: &str,
) -> Result<LegacyQuotaIncidentRekey> {
    let row = tx
        .query_row(
            "SELECT incident_id, revision, consecutive_failures, next_retry_at,
                    last_failure_kind, last_model_ref, opened_at, last_failed_at,
                    resolved_at
             FROM provider_quota_incidents WHERE identity_key = ?1",
            [legacy_key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        incident_id,
        revision,
        consecutive_failures,
        next_retry_at,
        last_failure_kind,
        last_model_ref,
        opened_at,
        last_failed_at,
        resolved_at,
    )) = row
    else {
        return Ok(LegacyQuotaIncidentRekey::NotFound);
    };
    if resolved_at.is_some() {
        return Ok(LegacyQuotaIncidentRekey::SkippedResolved);
    }
    let Some(last_model_ref) = last_model_ref.as_deref() else {
        record_legacy_rekey_diagnostic(tx, legacy_key, None, "missing_last_model_ref", now)?;
        return Ok(LegacyQuotaIncidentRekey::MissingModel);
    };
    if last_model_ref != available_model_ref {
        record_legacy_rekey_diagnostic(
            tx,
            legacy_key,
            Some(last_model_ref),
            "model_mismatch:expected_model_ref_missing_or_redacted",
            now,
        )?;
        return Ok(LegacyQuotaIncidentRekey::ModelMismatch);
    }
    let target_state: Option<Option<String>> = tx
        .query_row(
            "SELECT resolved_at
             FROM provider_quota_incidents
             WHERE identity_key = ?1",
            [target_key],
            |row| row.get(0),
        )
        .optional()?;
    match target_state {
        Some(None) => {
            record_legacy_rekey_diagnostic(
                tx,
                legacy_key,
                Some(last_model_ref),
                "target_active_incident_conflict",
                now,
            )?;
            return Ok(LegacyQuotaIncidentRekey::TargetConflict);
        }
        Some(Some(_)) => {
            // The target key is unique even for resolved incidents. Replace
            // the stale resolved row before copying the still-active legacy
            // evidence into that key.
            tx.execute(
                "DELETE FROM provider_quota_incidents
                 WHERE identity_key = ?1 AND resolved_at IS NOT NULL",
                [target_key],
            )?;
        }
        None => {}
    }
    tx.execute(
        "INSERT INTO provider_quota_incidents (
           identity_key, incident_id, revision, consecutive_failures,
           next_retry_at, last_failure_kind, last_model_ref, opened_at,
           last_failed_at, resolved_at, server_not_before, probe_token,
           probe_lease_until, cooldown_policy, cause_json, collateral_denials
         )
         SELECT ?2, incident_id, revision, consecutive_failures,
                next_retry_at, last_failure_kind, last_model_ref, opened_at,
                last_failed_at, resolved_at, server_not_before, probe_token,
                probe_lease_until, cooldown_policy, cause_json, collateral_denials
         FROM provider_quota_incidents
         WHERE identity_key = ?1 AND resolved_at IS NULL",
        params![legacy_key, target_key],
    )?;
    let deleted = tx.execute(
        "DELETE FROM provider_quota_incidents
         WHERE identity_key = ?1 AND incident_id = ?2 AND revision = ?3
           AND resolved_at IS NULL",
        params![legacy_key, incident_id, revision],
    )?;
    if deleted != 1 {
        anyhow::bail!("legacy quota incident changed during rekey");
    }
    let _ = (
        consecutive_failures,
        next_retry_at,
        last_failure_kind,
        opened_at,
        last_failed_at,
    );
    Ok(LegacyQuotaIncidentRekey::Migrated)
}

pub fn record_quota_failure(
    tx: &Transaction<'_>,
    identity_key: &str,
    incident_id: &str,
    failed_at: &str,
    next_retry_at: Option<&str>,
    failure_kind: &str,
    model_ref: &str,
) -> Result<ProviderQuotaIncident> {
    tx.execute(
        "INSERT INTO provider_quota_incidents (
            identity_key, incident_id, revision, consecutive_failures,
            next_retry_at, last_failure_kind, last_model_ref,
            opened_at, last_failed_at, resolved_at
         ) VALUES (?1, ?2, 1, 1, ?3, ?4, ?5, ?6, ?6, NULL)
         ON CONFLICT(identity_key) DO UPDATE SET
            revision = provider_quota_incidents.revision + 1,
            consecutive_failures = CASE
                WHEN provider_quota_incidents.resolved_at IS NULL
                THEN provider_quota_incidents.consecutive_failures + 1
                ELSE 1
            END,
            incident_id = CASE
                WHEN provider_quota_incidents.resolved_at IS NULL
                THEN provider_quota_incidents.incident_id
                ELSE excluded.incident_id
            END,
            next_retry_at = excluded.next_retry_at,
            last_failure_kind = excluded.last_failure_kind,
            last_model_ref = excluded.last_model_ref,
            last_failed_at = excluded.last_failed_at,
            opened_at = CASE
                WHEN provider_quota_incidents.resolved_at IS NULL
                THEN provider_quota_incidents.opened_at
                ELSE excluded.opened_at
            END,
            resolved_at = NULL",
        rusqlite::params![
            identity_key,
            incident_id,
            next_retry_at,
            failure_kind,
            model_ref,
            failed_at
        ],
    )?;
    Ok(read_quota_incident(tx, identity_key)?)
}

pub fn quota_incident(
    connection: &Connection,
    identity_key: &str,
) -> Result<Option<ProviderQuotaIncident>> {
    read_quota_incident(connection, identity_key)
        .optional()
        .map_err(Into::into)
}

fn read_quota_incident(
    connection: &Connection,
    identity_key: &str,
) -> rusqlite::Result<ProviderQuotaIncident> {
    connection.query_row(
        "SELECT identity_key, incident_id, revision, consecutive_failures,
            next_retry_at, last_failure_kind, last_model_ref,
            opened_at, last_failed_at, resolved_at, collateral_denials
     FROM provider_quota_incidents WHERE identity_key = ?1",
        [identity_key],
        |row| {
            Ok(ProviderQuotaIncident {
                identity_key: row.get(0)?,
                incident_id: row.get(1)?,
                revision: row.get(2)?,
                consecutive_failures: row.get(3)?,
                next_retry_at: row.get(4)?,
                last_failure_kind: row.get(5)?,
                last_model_ref: row.get(6)?,
                opened_at: row.get(7)?,
                last_failed_at: row.get(8)?,
                resolved_at: row.get(9)?,
                collateral_denials: row.get(10)?,
            })
        },
    )
}

/// Count a rejection of a different model while this model's quota incident
/// remains the active trigger. Same-model failures are not collateral denials.
pub fn record_quota_collateral_denial(
    tx: &Transaction<'_>,
    identity_key: &str,
    candidate_model_ref: &str,
) -> Result<bool> {
    let updated = tx.execute(
        "UPDATE provider_quota_incidents
         SET collateral_denials = collateral_denials + 1
         WHERE identity_key = ?1
           AND resolved_at IS NULL
           AND last_model_ref IS NOT NULL
           AND last_model_ref <> ?2",
        params![identity_key, candidate_model_ref],
    )?;
    Ok(updated == 1)
}

pub fn update_quota_retry_at(
    tx: &Transaction<'_>,
    identity_key: &str,
    next_retry_at: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE provider_quota_incidents
         SET revision = revision + 1, next_retry_at = ?2
         WHERE identity_key = ?1 AND resolved_at IS NULL",
        rusqlite::params![identity_key, next_retry_at],
    )?;
    Ok(())
}

pub fn resolve_quota_incident(
    tx: &Transaction<'_>,
    identity_key: &str,
    resolved_at: &str,
) -> Result<bool> {
    let updated = tx.execute(
        "UPDATE provider_quota_incidents
         SET revision = revision + 1, consecutive_failures = 0,
             next_retry_at = NULL, resolved_at = ?2
         WHERE identity_key = ?1 AND resolved_at IS NULL",
        rusqlite::params![identity_key, resolved_at],
    )?;
    Ok(updated == 1)
}

#[cfg(test)]
mod tests;
