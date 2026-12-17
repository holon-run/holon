//! One direct connection and scheduler per eligible source. The worker registry
//! still owns one cancellable membership per binding, never a shared position.
use super::*;
use crate::mcp::credentials::{
    build_connect_options_with_fingerprint, credential_profile_fingerprint,
    CREDENTIAL_STORE_LOCK_TIMEOUT,
};
use holon_config::{
    credential_store_path, load_credential_store_at, ConnectorTransportConfigFile,
    CredentialStoreLock, McpSessionScope,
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

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    connector: String,
    config: [u8; 32],
    event: String,
    arguments: String,
    max_events: u64,
}

pub(super) struct Admission {
    key: Key,
    subscription: PersistedMcpSubscriptionConfig,
    installation: ConnectorInstanceConfigFile,
}

// Only audited stateless reads: the plugin encodes all progress in the
// returned cursor. Never infer replayability from a repo or grant alone.
fn eligible(installation: &ConnectorInstanceConfigFile, event: &str) -> bool {
    let ConnectorTransportConfigFile::Stdio { program, .. } = &installation.transport else {
        return false;
    };
    installation.poll_scope() == McpSessionScope::Shared
        && Path::new(program).file_name().and_then(|n| n.to_str()) == Some("agentinbox-github-mcp")
        && matches!(
            event,
            "github.repo.events"
                | "github.repo.ci_runs"
                | "github.pr.activity"
                | "github.pr.checks_settled"
        )
}

pub(super) fn admit(host: &RuntimeHost, binding: &InboxBinding) -> Option<Admission> {
    let subscription: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).ok()?;
    if subscription.delivery_mode != "poll" {
        return None;
    }
    let installation =
        authorize_subscription(host, &binding.spec.owner_agent_id, &subscription).ok()?;
    if !eligible(&installation, &subscription.event_name) {
        return None;
    }
    let key = Key {
        connector: subscription.connector_id.clone(),
        config: Sha256::digest(serde_json::to_vec(&installation).ok()?).into(),
        event: subscription.event_name.clone(),
        arguments: canonical_json_object(&subscription.arguments),
        max_events: DEFAULT_POLL_MAX_EVENTS,
    };
    Some(Admission {
        key,
        subscription,
        installation,
    })
}

#[derive(Default)]
pub(crate) struct PollGroups(Mutex<HashMap<Key, Group>>);

struct Group {
    tx: mpsc::UnboundedSender<Member>,
    members: usize,
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

struct Member {
    owner: String,
    id: String,
    generation: u64,
    config: Value,
    sub: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
    // Send the durable snapshot to re-admit, or drop on retirement.
    readmit: oneshot::Sender<InboxBinding>,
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
    // Join synchronously so startup still registers the whole initial batch.
    let mut membership = join(&host, binding, &cancel, admission);
    tokio::spawn(async move {
        loop {
            let (key, readmit) = membership;
            let next = tokio::select! {
                _ = cancel.cancelled() => None,
                result = readmit => result.ok(),
            };
            leave(&host, &key).await;
            let Some(binding) = next.filter(|_| !cancel.is_cancelled()) else {
                break;
            };
            let Some(admission) = admit(&host, &binding) else {
                run_subscription_worker(host, binding, cancel).await;
                break;
            };
            membership = join(&host, binding, &cancel, admission);
        }
    })
}

fn join(
    host: &RuntimeHost,
    binding: InboxBinding,
    cancel: &CancellationToken,
    admission: Admission,
) -> (Key, oneshot::Receiver<InboxBinding>) {
    let Admission {
        key,
        subscription,
        installation,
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
        let mut groups = host.inner.mcp_host.poll_groups.0.lock().unwrap();
        let group = groups.entry(key.clone()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            let stop = host.inner.mcp_host.shutdown_token.child_token();
            let handle = tokio::spawn(run(host.clone(), Arc::new(installation), rx, stop.clone()));
            Group {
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

async fn leave(host: &RuntimeHost, key: &Key) {
    let last = {
        let mut groups = host.inner.mcp_host.poll_groups.0.lock().unwrap();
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
    installation: Arc<ConnectorInstanceConfigFile>,
    credential: Option<String>,
}

impl Fence {
    pub(super) fn lock_identity(
        &self,
        host: &RuntimeHost,
        current: &ConnectorInstanceConfigFile,
    ) -> Result<Option<CredentialStoreLock>, InboxError> {
        let changed = || InboxError::Invalid("poll identity changed");
        if current != self.installation.as_ref() {
            return Err(changed());
        }
        let Some(profile) = &current.credential_profile else {
            return self
                .credential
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
        if self.credential.as_ref() != Some(&digest) {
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
        installation: &ConnectorInstanceConfigFile,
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
        if current != *installation {
            return Ok(Some(binding));
        }
        self.checkpoint = binding.remote_checkpoint;
        Ok(None)
    }
}

struct Connection {
    client: McpClient,
    credential: Option<String>,
}

async fn close(connection: &mut Option<Connection>) {
    if let Some(old) = connection.take() {
        let _ = old.client.close().await;
    }
}

async fn run(
    host: RuntimeHost,
    installation: Arc<ConnectorInstanceConfigFile>,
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
                if let Some(next) = next {members.push(next);continue;}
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
            match member.prepare(&host, &installation).await {
                Ok(None) => ready.push(member),
                Ok(Some(binding)) => {
                    let _ = member.readmit.send(binding);
                }
                Err(CommitError::StopWorker) => {}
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
        let page = tokio::select! {
            _ = stop.cancelled() => break,
            page = fetch(&host, &installation, &batch[0], &mut connection) => page,
        };
        match page {
            Err((summary, kind)) => {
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
            Ok(page) => {
                let credential = connection.as_ref().unwrap().credential.clone();
                let min = installation.min_poll_interval_ms();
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
                        installation: installation.clone(),
                        credential: credential.clone(),
                    };
                    let progress = McpBatchProgress::Poll {
                        cursor: page.cursor.clone(),
                        truncated: page.truncated,
                        fence: Some(fence),
                    };
                    match commit_mcp_items(
                        &host,
                        &m.owner,
                        &m.id,
                        m.generation,
                        &m.sub,
                        "stdio",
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
    installation: &ConnectorInstanceConfigFile,
    member: &Member,
    connection: &mut Option<Connection>,
) -> Result<uxc_mcp::PollEventsResult, (String, Option<McpSubscriptionFailureKind>)> {
    // The credential is a live dimension of the key, not fixed at registration.
    // Each batch resolves exactly one profile, and never reuses a stale client.
    let (options, credential) = build_connect_options_with_fingerprint(
        &host.config().home_dir,
        &member.sub.connector_id,
        installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await
    .map_err(|e| {
        (
            "MCP stdio connection configuration failed".into(),
            diagnosis::host_failure(&e, "stdio"),
        )
    })?;
    if connection
        .as_ref()
        .is_some_and(|c| c.credential != credential)
    {
        close(connection).await;
    }
    if connection.is_none() {
        let client = McpClient::connect(options).await.map_err(|e| {
            (
                stdio_poll_error_summary("connect", &e),
                diagnosis::client_failure(&e, "stdio"),
            )
        })?;
        *connection = Some(Connection { client, credential });
    }
    let mut params = PollEventsParams::new(member.sub.event_name.clone());
    params.arguments = member.sub.arguments.clone();
    params.cursor = member.checkpoint.clone();
    params.max_events = Some(DEFAULT_POLL_MAX_EVENTS);
    connection
        .as_mut()
        .unwrap()
        .client
        .poll_events_once(params)
        .await
        .map_err(|e| {
            (
                stdio_poll_error_summary("events/poll", &e),
                diagnosis::client_failure(&e, "stdio"),
            )
        })
}
