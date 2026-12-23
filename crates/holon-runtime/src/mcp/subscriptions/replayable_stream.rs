//! Replayable Source Stream scheduler (`Source Host -> Stream -> Subscription`).
//!
//! Coalesces upstream `events/poll` fetches for verified replayable GitHub event
//! sources within a single daemon without sharing binding checkpoints, filters,
//! dedup state, authorization, delivery, ACK, or wakes.

use super::*;
use crate::mcp::credentials::{
    build_connect_options_with_fingerprint, credential_profile_fingerprint,
    CREDENTIAL_STORE_LOCK_TIMEOUT,
};
use holon_config::{
    credential_store_path, load_credential_store_at, ConnectorPackageProtocol,
    ConnectorPackageSource, ConnectorTransportConfigFile, CredentialStoreLock,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};
use uxc_mcp::{EventConsumptionMode, EventDescriptor, EventRecoveryMode, McpDiscovery};

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

const AUDITED_GITHUB_REPLAYABLE_EVENTS: &[&str] = &[
    "github.repo.events",
    "github.repo.ci_runs",
    "github.pr.activity",
    "github.pr.checks_settled",
];

const AUDITED_GITHUB_SERVER_NAMES: &[&str] = &[
    "agentinbox-github-mcp",
    "@holon-run/agentinbox-plugin-github",
];

/// Outcome of verifying live MCP handshake + event descriptor semantics for a
/// replayable Source Stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReplayableVerification {
    /// Source explicitly declared contract v1 `replayable` + `cursor_replay`
    /// semantics on an audited GitHub server and descriptor.
    VerifiedCursorReplay,
    /// Source could not be confirmed as safely replayable/coalesceable (e.g.
    /// omitted `io.holon.consumption`, missing `cursor_replay`, or unexpected
    /// server identity). Must stay isolated per subscription.
    Unverified,
    /// Source declared exclusive single-consumer mode or malformed/unsupported
    /// consumption metadata and must fail closed.
    FailClosed(String),
}

/// Returns true when `event_name` is an audited replayable GitHub descriptor.
pub(super) fn is_audited_github_replayable_event(event_name: &str) -> bool {
    AUDITED_GITHUB_REPLAYABLE_EVENTS.contains(&event_name)
}

/// Verify live MCP server discovery + event descriptor semantics before
/// permitting coalesced replayable Stream collection.
pub(super) fn verify_replayable_stream_semantics(
    discovery: &McpDiscovery,
    descriptor: &EventDescriptor,
) -> ReplayableVerification {
    verify_replayable_stream_semantics_parts(
        discovery.capabilities.events,
        discovery
            .server_info
            .as_ref()
            .map(|info| info.name.as_str()),
        descriptor,
    )
}

fn verify_replayable_stream_semantics_parts(
    events_capable: bool,
    server_name: Option<&str>,
    descriptor: &EventDescriptor,
) -> ReplayableVerification {
    if !events_capable {
        return ReplayableVerification::FailClosed(
            "MCP server does not advertise io.modelcontextprotocol/events".to_owned(),
        );
    }
    match descriptor.consumption_declaration() {
        Ok(Some(decl)) => match (decl.mode, decl.recovery) {
            (EventConsumptionMode::ExclusiveSingleConsumer, _) => {
                return ReplayableVerification::FailClosed(format!(
                    "exclusive single-consumer event '{}' cannot run on a replayable stream",
                    descriptor.name
                ));
            }
            (EventConsumptionMode::Replayable, Some(EventRecoveryMode::CursorReplay)) => {}
            (EventConsumptionMode::Replayable, _) => {
                return ReplayableVerification::Unverified;
            }
            _ => {
                return ReplayableVerification::FailClosed(
                    "invalid io.holon.consumption metadata".to_owned(),
                );
            }
        },
        Ok(None) => return ReplayableVerification::Unverified,
        Err(err) => return ReplayableVerification::FailClosed(err.to_string()),
    }

    let server_name_ok =
        server_name.is_some_and(|name| AUDITED_GITHUB_SERVER_NAMES.contains(&name));
    if !server_name_ok {
        return ReplayableVerification::Unverified;
    }

    if !is_audited_github_replayable_event(&descriptor.name) {
        return ReplayableVerification::Unverified;
    }

    let supports_poll =
        descriptor.delivery.is_empty() || descriptor.delivery.iter().any(|mode| mode == "poll");
    if !supports_poll {
        return ReplayableVerification::Unverified;
    }

    ReplayableVerification::VerifiedCursorReplay
}

/// Compute a secret-free digest of an installation's effective collection
/// configuration, intentionally excluding tool-only session pool knobs
/// (`session_scope`, `idle_ttl_secs`, `exclusive_keys`) and display-only
/// fields (`description`).
///
/// Returns `None` when the installation is not an audited GitHub replayable
/// stream candidate (including legacy explicit `poll_scope: "per_agent"`,
/// custom packages, HTTP transports, or arbitrary local binaries).
pub(super) fn effective_github_collection_config_digest(
    home_dir: &Path,
    installation: &ConnectorInstanceConfigFile,
) -> Option<[u8; 32]> {
    if !installation.enabled
        || !installation.transport.launch_permitted()
        || installation.forces_isolated_polling()
    {
        return None;
    }

    let transport_value = match &installation.transport {
        ConnectorTransportConfigFile::Package {
            source: ConnectorPackageSource::Official,
            id,
            version,
            protocol: Some(ConnectorPackageProtocol::Mcp),
            mcp_transport: None | Some(holon_config::ConnectorPackageMcpTransport::Stdio),
            config,
            allow_launch: true,
        } => {
            if !matches!(id.as_str(), "github-mcp" | "agentinbox-github-mcp") {
                return None;
            }
            let verified = crate::mcp::packages::load_package(
                home_dir,
                ConnectorPackageSource::Official,
                id,
                version,
            )
            .ok()?;
            if verified.lock.source != ConnectorPackageSource::Official || !verified.lock.is_mcp() {
                return None;
            }
            let mcp_spec = verified.lock.mcp_spec().ok()?;
            let file_digests: Vec<Value> = verified
                .lock
                .files
                .iter()
                .map(|file| {
                    json!({
                        "path": file.path,
                        "bytes": file.bytes,
                        "sha256": file.sha256,
                    })
                })
                .collect();
            json!({
                "kind": "package",
                "source": "official",
                "id": id,
                "version": version,
                "config": config,
                "mcp": mcp_spec,
                "files": file_digests,
            })
        }
        ConnectorTransportConfigFile::Stdio { program, args } => {
            if source_host::derive_trusted_provider_id(installation).as_deref()
                != Some("github-mcp")
            {
                return None;
            }
            json!({
                "kind": "stdio",
                "program": program,
                "args": args,
            })
        }
        _ => return None,
    };

    let canonical = json!({
        "transport": transport_value,
        "credential_profile": installation.credential_profile,
        "env": installation.env,
        "min_poll_interval_ms": installation.min_poll_interval_ms(),
        "connect_timeout_ms": installation.connect_timeout_ms(),
        "request_timeout_ms": installation.request_timeout_ms(),
        "close_timeout_ms": installation.close_timeout_ms(),
    });
    let bytes = serde_json::to_vec(&canonical).ok()?;
    Some(Sha256::digest(&bytes).into())
}

fn load_credential_version_fingerprint(
    home_dir: &Path,
    profile_id: Option<&str>,
) -> Option<String> {
    let profile_id = profile_id?;
    let path = credential_store_path(home_dir);
    load_credential_store_at(&path).ok().and_then(|store| {
        store
            .profiles
            .get(profile_id)
            .map(credential_profile_fingerprint)
    })
}

fn compute_auth_boundary_digest(
    connector_id: &str,
    delivery_mode: &str,
    credential_profile: Option<&str>,
    credential_version: Option<&str>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for (tag, value) in [
        ("connector_id", Some(connector_id)),
        ("delivery_mode", Some(delivery_mode)),
        ("credential_profile", credential_profile),
        ("credential_version", credential_version),
    ] {
        hasher.update(tag.as_bytes());
        hasher.update(b":");
        match value {
            Some(v) => {
                hasher.update(b"1:");
                hasher.update((v.len() as u64).to_le_bytes());
                hasher.update(v.as_bytes());
            }
            None => {
                hasher.update(b"0:");
            }
        }
    }
    hasher.finalize().into()
}

fn extract_repo_scope(arguments: &Map<String, Value>) -> Option<String> {
    arguments
        .get("repo")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct ReplayableStreamKey {
    connector_id: String,
    effective_config_digest: [u8; 32],
    auth_boundary_digest: [u8; 32],
    event_name: String,
    repo_scope: Option<String>,
    canonical_arguments: String,
    max_events: u64,
}

#[derive(Clone)]
struct StreamIdentity {
    effective_config_digest: [u8; 32],
    credential_profile: Option<String>,
    credential_version: Option<String>,
    installation: Arc<ConnectorInstanceConfigFile>,
    transport_kind: &'static str,
}

pub(super) struct Admission {
    key: ReplayableStreamKey,
    identity: StreamIdentity,
    subscription: PersistedMcpSubscriptionConfig,
}

pub(super) fn admit(host: &RuntimeHost, binding: &InboxBinding) -> Option<Admission> {
    let subscription: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).ok()?;
    if subscription.delivery_mode != "poll" {
        return None;
    }
    if !is_audited_github_replayable_event(&subscription.event_name) {
        return None;
    }
    let installation =
        authorize_subscription(host, &binding.spec.owner_agent_id, &subscription).ok()?;
    let home_dir = &host.config().home_dir;
    let effective_config_digest =
        effective_github_collection_config_digest(home_dir, &installation)?;
    let credential_version =
        load_credential_version_fingerprint(home_dir, installation.credential_profile.as_deref());
    let auth_boundary_digest = compute_auth_boundary_digest(
        &subscription.connector_id,
        &subscription.delivery_mode,
        installation.credential_profile.as_deref(),
        credential_version.as_deref(),
    );
    let repo_scope = extract_repo_scope(&subscription.arguments);
    let canonical_arguments = canonical_json_object(&subscription.arguments);
    let key = ReplayableStreamKey {
        connector_id: subscription.connector_id.clone(),
        effective_config_digest,
        auth_boundary_digest,
        event_name: subscription.event_name.clone(),
        repo_scope,
        canonical_arguments,
        max_events: DEFAULT_POLL_MAX_EVENTS,
    };
    let transport_kind = installation.transport.kind_str();
    let identity = StreamIdentity {
        effective_config_digest,
        credential_profile: installation.credential_profile.clone(),
        credential_version,
        installation: Arc::new(installation),
        transport_kind,
    };
    Some(Admission {
        key,
        identity,
        subscription,
    })
}

#[derive(Default)]
pub(crate) struct ReplayableStreams(Mutex<HashMap<ReplayableStreamKey, StreamGroup>>);

struct StreamGroup {
    tx: mpsc::UnboundedSender<Member>,
    members: usize,
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

enum ReAdmit {
    /// Config or credential version changed: re-evaluate admission.
    Rejoin(InboxBinding),
    /// Live handshake could not verify replayable semantics: transition this
    /// subscription cleanly to isolated per-binding execution.
    Isolate(InboxBinding),
}

struct Member {
    owner: String,
    id: String,
    generation: u64,
    config: Value,
    sub: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
    // Send transition directive to re-admit or isolate, or drop on retirement.
    readmit: oneshot::Sender<ReAdmit>,
    due: Instant,
    checkpoint: Option<String>,
    burst: usize,
    retry: Duration,
}

pub(super) fn register(
    host: RuntimeHost,
    binding: InboxBinding,
    cancel: CancellationToken,
    admission: Admission,
) -> JoinHandle<()> {
    // Join synchronously so startup still registers the whole initial batch
    // under `worker_lifecycle_lock` before the first fetch runs.
    let mut membership = join(&host, binding, &cancel, admission);
    tokio::spawn(async move {
        loop {
            let (key, readmit) = membership;
            let next = tokio::select! {
                _ = cancel.cancelled() => None,
                result = readmit => result.ok(),
            };
            leave(&host, &key).await;
            let Some(directive) = next.filter(|_| !cancel.is_cancelled()) else {
                break;
            };
            match directive {
                ReAdmit::Isolate(binding) => {
                    run_subscription_worker(host, binding, cancel).await;
                    break;
                }
                ReAdmit::Rejoin(binding) => {
                    let Some(admission) = admit(&host, &binding) else {
                        run_subscription_worker(host, binding, cancel).await;
                        break;
                    };
                    membership = join(&host, binding, &cancel, admission);
                }
            }
        }
    })
}

fn join(
    host: &RuntimeHost,
    binding: InboxBinding,
    cancel: &CancellationToken,
    admission: Admission,
) -> (ReplayableStreamKey, oneshot::Receiver<ReAdmit>) {
    let Admission {
        key,
        identity,
        subscription,
    } = admission;
    let (readmit, rx) = oneshot::channel();
    let member = Member {
        owner: binding.spec.owner_agent_id,
        id: binding.spec.binding_id,
        generation: binding.generation,
        config: binding.spec.config,
        sub: subscription,
        cancel: cancel.clone(),
        readmit,
        due: Instant::now(),
        checkpoint: binding.remote_checkpoint,
        burst: 0,
        retry: INITIAL_RETRY_BACKOFF,
    };
    {
        let mut groups = host.inner.mcp_host.replayable_streams.0.lock().unwrap();
        let group = groups.entry(key.clone()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            let stop = host.inner.mcp_host.shutdown_token.child_token();
            let handle = tokio::spawn(run(host.clone(), identity, rx, stop.clone()));
            StreamGroup {
                tx,
                members: 0,
                stop,
                handle,
            }
        });
        group.members += 1;
        let _ = group.tx.send(member);
    }
    (key, rx)
}

async fn leave(host: &RuntimeHost, key: &ReplayableStreamKey) {
    let last = {
        let mut groups = host.inner.mcp_host.replayable_streams.0.lock().unwrap();
        let group = groups.get_mut(key).unwrap();
        group.members -= 1;
        if group.members == 0 {
            groups.remove(key)
        } else {
            None
        }
    };
    if let Some(group) = last {
        group.stop.cancel();
        let _ = group.handle.await;
    }
}

pub(super) struct Fence {
    pub(super) cancel: CancellationToken,
    pub(super) checkpoint: Option<String>,
    pub(super) config: Value,
    effective_config_digest: [u8; 32],
    credential_profile: Option<String>,
    credential_version: Option<String>,
}

impl Fence {
    pub(super) fn lock_identity(
        &self,
        host: &RuntimeHost,
        current: &ConnectorInstanceConfigFile,
    ) -> Result<Option<CredentialStoreLock>, InboxError> {
        let changed = || InboxError::Invalid("poll identity changed");
        let Some(current_digest) =
            effective_github_collection_config_digest(&host.config().home_dir, current)
        else {
            return Err(changed());
        };
        if current_digest != self.effective_config_digest
            || current.credential_profile != self.credential_profile
        {
            return Err(changed());
        }
        let Some(profile) = &current.credential_profile else {
            return self
                .credential_version
                .is_none()
                .then_some(None)
                .ok_or_else(changed);
        };
        let path = credential_store_path(&host.config().home_dir);
        let guard = CredentialStoreLock::acquire_blocking(&path, CREDENTIAL_STORE_LOCK_TIMEOUT)
            .map_err(|_| InboxError::Invalid(AUTHORIZATION_UNAVAILABLE))?;
        let digest = load_credential_store_at(&path)
            .ok()
            .and_then(|store| {
                store
                    .profiles
                    .get(profile)
                    .map(credential_profile_fingerprint)
            })
            .ok_or_else(changed)?;
        if self.credential_version.as_ref() != Some(&digest) {
            return Err(changed());
        }
        Ok(Some(guard))
    }
}

impl Member {
    // A recovering member must not extend the healthy batch's backoff.
    fn idle(&self) -> bool {
        self.burst == 0 && self.retry == INITIAL_RETRY_BACKOFF
    }

    fn backoff(&mut self) {
        self.burst = 0;
        self.due = Instant::now() + self.retry;
        self.retry = (self.retry * 2).min(MAX_RETRY_BACKOFF);
    }

    async fn prepare(
        &mut self,
        host: &RuntimeHost,
        identity: &StreamIdentity,
    ) -> Result<Option<InboxBinding>, CommitError> {
        if self.cancel.is_cancelled() {
            return Err(CommitError::StopWorker);
        }
        if self.sub.expires_at.is_some_and(|ttl| ttl <= Utc::now()) {
            retire_subscription(
                host,
                &self.owner,
                &self.id,
                self.generation,
                Some(BindingStopReason::Expired),
                None,
            )
            .await;
            return Err(CommitError::StopWorker);
        }
        let current =
            check_worker_authorization(host, &self.owner, &self.id, self.generation, &self.sub)
                .await?;
        let binding = load_current_binding(host, &self.owner, &self.id, self.generation)
            .await
            .ok_or(CommitError::StopWorker)?;
        if binding.spec.config != self.config {
            return Err(CommitError::StopWorker);
        }
        let home_dir = &host.config().home_dir;
        let current_digest = effective_github_collection_config_digest(home_dir, &current);
        let current_cred =
            load_credential_version_fingerprint(home_dir, current.credential_profile.as_deref());
        if current_digest != Some(identity.effective_config_digest)
            || current.credential_profile != identity.credential_profile
            || current_cred != identity.credential_version
        {
            return Ok(Some(binding));
        }
        self.checkpoint = binding.remote_checkpoint;
        Ok(None)
    }
}

struct Connection {
    client: McpClient,
    credential_version: Option<String>,
}

async fn close(connection: &mut Option<Connection>) {
    if let Some(old) = connection.take() {
        let _ = old.client.close().await;
    }
}

enum FetchOutcome {
    Page(uxc_mcp::PollEventsResult),
    UnverifiedSemantics,
    FailClosed(String),
    IdentityChanged,
    TransportError(String, Option<McpSubscriptionFailureKind>),
}

async fn handoff_member(host: &RuntimeHost, member: Member, isolate: bool) {
    if member.cancel.is_cancelled() {
        return;
    }
    if let Some(binding) =
        load_current_binding(host, &member.owner, &member.id, member.generation).await
    {
        let directive = if isolate {
            ReAdmit::Isolate(binding)
        } else {
            ReAdmit::Rejoin(binding)
        };
        let _ = member.readmit.send(directive);
    }
}

async fn run(
    host: RuntimeHost,
    identity: StreamIdentity,
    mut rx: mpsc::UnboundedReceiver<Member>,
    stop: CancellationToken,
) {
    // Startup/reload registers the whole persisted set under this lock. Do not
    // issue the first read against a partial set, or wait on shutdown's lock.
    tokio::select! {
        _ = stop.cancelled() => return,
        _ = host.inner.mcp_host.worker_lifecycle_lock.lock() => {}
    }
    let mut members = Vec::new();
    let mut connection = None;
    loop {
        while let Ok(member) = rx.try_recv() {
            members.push(member);
        }
        members.retain(|m| !m.cancel.is_cancelled());
        // A later join or a catch-up page can reach the same cursor on a
        // different tick. Align healthy idle members at the latest legal
        // deadline, without slowing burst pages or inheriting retry delays.
        let mut deadlines = HashMap::new();
        for m in members.iter().filter(|m| m.idle()) {
            let due = deadlines.entry(m.checkpoint.clone()).or_insert(m.due);
            *due = (*due).max(m.due);
        }
        for m in members.iter_mut().filter(|m| m.idle()) {
            m.due = deadlines[&m.checkpoint];
        }
        let delay = members
            .iter()
            .map(|m| {
                let due = m.due.saturating_duration_since(Instant::now());
                m.sub.expires_at.map_or(due, |ttl| {
                    due.min((ttl - Utc::now()).to_std().unwrap_or_default())
                })
            })
            .min()
            .unwrap_or(Duration::from_secs(60));
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            next = rx.recv() => {
                if let Some(next) = next {
                    members.push(next);
                    continue;
                }
                break;
            }
            _ = tokio::time::sleep(delay) => {}
        }
        let now = Instant::now();
        let mut ready = Vec::new();
        let mut waiting = Vec::new();
        for mut member in members.drain(..) {
            if member.due > now && member.sub.expires_at.is_none_or(|ttl| ttl > Utc::now()) {
                waiting.push(member);
                continue;
            }
            match member.prepare(&host, &identity).await {
                Ok(None) => ready.push(member),
                Ok(Some(binding)) => {
                    let _ = member.readmit.send(ReAdmit::Rejoin(binding));
                }
                Err(CommitError::StopWorker) => {}
                Err(CommitError::IdentityChanged) => {
                    handoff_member(&host, member, false).await;
                }
                Err(CommitError::Retryable) => {
                    member.backoff();
                    waiting.push(member);
                }
            }
        }
        members = waiting;
        let Some(first) = ready.first() else { continue };
        let checkpoint = first.checkpoint.clone();
        // One page per turn. Rotate the chosen batch to the tail so divergent
        // checkpoints cannot starve each other, even with continuous hasMore.
        let (mut batch, rest): (Vec<_>, Vec<_>) =
            ready.into_iter().partition(|m| m.checkpoint == checkpoint);
        members.extend(rest);
        let outcome = tokio::select! {
            _ = stop.cancelled() => break,
            outcome = fetch(&host, &identity, &batch[0], &mut connection) => outcome,
        };
        match outcome {
            FetchOutcome::UnverifiedSemantics => {
                close(&mut connection).await;
                for m in batch.drain(..).chain(members.drain(..)) {
                    handoff_member(&host, m, true).await;
                }
            }
            FetchOutcome::FailClosed(reason) => {
                close(&mut connection).await;
                for m in batch {
                    if m.cancel.is_cancelled() {
                        continue;
                    }
                    record_health_degraded(
                        &host,
                        &m.owner,
                        &m.id,
                        m.generation,
                        &reason,
                        Some(McpSubscriptionFailureKind::InvalidConfiguration),
                    )
                    .await;
                }
            }
            FetchOutcome::IdentityChanged => {
                close(&mut connection).await;
                for m in batch.drain(..).chain(members.drain(..)) {
                    handoff_member(&host, m, false).await;
                }
            }
            FetchOutcome::TransportError(summary, kind) => {
                close(&mut connection).await;
                for mut m in batch {
                    if m.cancel.is_cancelled() {
                        continue;
                    }
                    record_health_degraded(
                        &host,
                        &m.owner,
                        &m.id,
                        m.generation,
                        &summary,
                        kind.clone(),
                    )
                    .await;
                    m.backoff();
                    members.push(m);
                }
            }
            FetchOutcome::Page(page) => {
                let credential_version = connection.as_ref().unwrap().credential_version.clone();
                let min = identity.installation.min_poll_interval_ms();
                let delay = Duration::from_millis(page.next_poll_ms.unwrap_or(min).max(min));
                let mut committed = Vec::new();
                for mut m in batch.drain(..) {
                    if m.cancel.is_cancelled() {
                        continue;
                    }
                    let fence = Fence {
                        cancel: m.cancel.clone(),
                        checkpoint: m.checkpoint.clone(),
                        config: m.config.clone(),
                        effective_config_digest: identity.effective_config_digest,
                        credential_profile: identity.credential_profile.clone(),
                        credential_version: credential_version.clone(),
                    };
                    let progress = McpBatchProgress::Poll {
                        cursor: page.cursor.clone(),
                        truncated: page.truncated,
                        fence: Some(PollFence::Replayable(fence)),
                    };
                    match commit_mcp_items(
                        &host,
                        &m.owner,
                        &m.id,
                        m.generation,
                        &m.sub,
                        identity.transport_kind,
                        &page.events,
                        progress,
                    )
                    .await
                    {
                        Ok(outcome) => {
                            if outcome.inserted > 0 {
                                host.notify_inbox_wake();
                            }
                            if m.sub.retire_on_terminal && outcome.saw_terminal {
                                retire_subscription(
                                    &host,
                                    &m.owner,
                                    &m.id,
                                    m.generation,
                                    Some(BindingStopReason::RetiredOnTerminal),
                                    None,
                                )
                                .await;
                                continue;
                            }
                            m.retry = INITIAL_RETRY_BACKOFF;
                            if page.cursor.as_deref() != Some("") {
                                m.checkpoint.clone_from(&page.cursor);
                            }
                            m.burst += 1;
                            committed.push(m);
                        }
                        Err(CommitError::StopWorker) => {}
                        Err(CommitError::IdentityChanged) => {
                            handoff_member(&host, m, false).await;
                        }
                        Err(CommitError::Retryable) => {
                            m.backoff();
                            members.push(m);
                        }
                    }
                }
                let now = Instant::now();
                for mut m in committed {
                    m.due = now;
                    if !page.has_more || m.burst >= MAX_BURST_POLL_PAGES {
                        m.burst = 0;
                        m.due += delay;
                    }
                    members.push(m);
                }
            }
        }
    }
    close(&mut connection).await;
}

async fn fetch(
    host: &RuntimeHost,
    identity: &StreamIdentity,
    member: &Member,
    connection: &mut Option<Connection>,
) -> FetchOutcome {
    // Re-resolve credentials on every batch so rotated/refreshed credentials
    // never reuse a stale connection or stream identity.
    let (options, credential_version) = match build_connect_options_with_fingerprint(
        &host.config().home_dir,
        &member.sub.connector_id,
        &identity.installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(err) => {
            return FetchOutcome::TransportError(
                "MCP stdio connection configuration failed".into(),
                diagnosis::host_failure(&err, "stdio"),
            );
        }
    };

    if credential_version != identity.credential_version {
        return FetchOutcome::IdentityChanged;
    }

    if connection
        .as_ref()
        .is_some_and(|c| c.credential_version != credential_version)
    {
        close(connection).await;
    }

    if connection.is_none() {
        let mut client = match McpClient::connect(options).await {
            Ok(client) => client,
            Err(err) => {
                return FetchOutcome::TransportError(
                    stdio_poll_error_summary("connect", &err),
                    diagnosis::client_failure(&err, "stdio"),
                );
            }
        };
        let discovery = match client.discover().await {
            Ok(discovery) => discovery,
            Err(err) => {
                let _ = client.close().await;
                return FetchOutcome::TransportError(
                    stdio_poll_error_summary("server/discover", &err),
                    diagnosis::client_failure(&err, "stdio"),
                );
            }
        };
        let descriptor = match find_event_descriptor(&mut client, &member.sub.event_name).await {
            Ok(descriptor) => descriptor,
            Err(McpHostError::Client(err)) => {
                let _ = client.close().await;
                return FetchOutcome::TransportError(
                    stdio_poll_error_summary("events/list", &err),
                    diagnosis::client_failure(&err, "stdio"),
                );
            }
            Err(err) => {
                let _ = client.close().await;
                return FetchOutcome::FailClosed(err.to_string());
            }
        };
        match verify_replayable_stream_semantics(&discovery, &descriptor) {
            ReplayableVerification::VerifiedCursorReplay => {}
            ReplayableVerification::Unverified => {
                let _ = client.close().await;
                return FetchOutcome::UnverifiedSemantics;
            }
            ReplayableVerification::FailClosed(reason) => {
                let _ = client.close().await;
                return FetchOutcome::FailClosed(reason);
            }
        }
        *connection = Some(Connection {
            client,
            credential_version,
        });
    }

    let mut params = PollEventsParams::new(member.sub.event_name.clone());
    params.arguments = member.sub.arguments.clone();
    params.cursor = member.checkpoint.clone();
    params.max_events = Some(DEFAULT_POLL_MAX_EVENTS);
    match connection
        .as_mut()
        .unwrap()
        .client
        .poll_events_once(params)
        .await
    {
        Ok(page) => FetchOutcome::Page(page),
        Err(err) => FetchOutcome::TransportError(
            stdio_poll_error_summary("events/poll", &err),
            diagnosis::client_failure(&err, "stdio"),
        ),
    }
}
