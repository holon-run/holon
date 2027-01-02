//! One outage budget per binding generation, independent of worker lifetime.
//! No plugin or connection lease is needed to deliver a local health event.
use super::*;
use crate::mcp::subscriptions::{authorize_subscription, AuthorizationError};
use holon_config::{persisted_config_path, with_persisted_config_read_lock};
use holon_inbox::{BindingScope, Receipt};
use tokio::time::Instant;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) struct Key {
    owner: String,
    id: String,
    generation: u64,
}

impl Key {
    pub fn new(owner: &str, id: &str, generation: u64) -> Self {
        Self {
            owner: owner.into(),
            id: id.into(),
            generation,
        }
    }
}

#[derive(Default)]
pub(super) struct Outages {
    rounds: StdMutex<HashMap<Key, Incident>>,
    tasks: StdMutex<Vec<JoinHandle<()>>>,
}

#[derive(Clone)]
struct Incident {
    id: uuid::Uuid,
    online: Option<Instant>,
    delivered: bool,
    changed: Arc<tokio::sync::Notify>,
}

impl Outages {
    pub async fn drain(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            let _ = task.await;
        }
        self.rounds.lock().unwrap().clear();
    }

    fn begin(&self, key: &Key) -> Option<uuid::Uuid> {
        let mut rounds = self.rounds.lock().unwrap();
        if rounds.contains_key(key) {
            return None;
        }
        let id = uuid::Uuid::new_v4();
        rounds.insert(
            key.clone(),
            Incident {
                id,
                online: None,
                delivered: false,
                changed: Default::default(),
            },
        );
        Some(id)
    }

    pub fn online(&self, key: &Key) {
        if let Some(round) = self.rounds.lock().unwrap().get_mut(key) {
            round.online.get_or_insert_with(Instant::now);
        }
    }

    pub fn progress(&self, key: &Key) {
        self.rounds.lock().unwrap().remove(key);
    }

    pub fn disconnected(&self, key: &Key, window: Duration) -> bool {
        let mut rounds = self.rounds.lock().unwrap();
        if let Some(round) = rounds.get_mut(key) {
            if round.online.take().is_some_and(|t| t.elapsed() >= window) {
                rounds.remove(key);
            } else {
                return true;
            }
        }
        false
    }

    pub fn recheck(&self, key: &Key) {
        if let Some(round) = self.rounds.lock().unwrap().get(key) {
            round.changed.notify_one();
        }
    }
}

// Only resume a pending baseline, not a resolved historical gap. The caller
// has validated the live installation, descriptor and exclusive lease.
pub(super) async fn resume(expiry: &cursor_expiry::Expiry<'_>) -> anyhow::Result<()> {
    let owner = expiry.fence.owner_agent_id.clone();
    let id = expiry.binding_id.to_owned();
    let generation = expiry.generation;
    let pending = expiry
        .host
        .with_inbox(move |store| {
            Ok(store
                .mcp_subscription_diagnostic_rows(&owner, Some(&id))?
                .iter()
                .any(|row| {
                    row.generation == generation
                        && row.status == BindingStatus::Degraded
                        && row.gap_detected
                        && !row.has_checkpoint
                        && row.failure_kind == Some(McpSubscriptionFailureKind::CursorExpired)
                }))
        })
        .await?;
    if pending && !expiry.fence.cancel.is_cancelled() {
        monitor(expiry, Instant::now());
    }
    Ok(())
}

pub(super) async fn mark_disconnected(expiry: &cursor_expiry::Expiry<'_>) {
    let fence = expiry.fence.clone();
    let id = expiry.binding_id.to_owned();
    let generation = expiry.generation;
    let _ = expiry
        .host
        .with_inbox(move |store| {
            store.record_mcp_disconnect_if_active(
                BindingScope {
                    owner_agent_id: &fence.owner_agent_id,
                    binding_id: &id,
                    generation,
                },
                &fence.config,
                || !fence.cancel.is_cancelled(),
            )
        })
        .await;
}

pub(super) fn monitor(expiry: &cursor_expiry::Expiry<'_>, started: Instant) {
    let key = Key::new(
        &expiry.fence.owner_agent_id,
        expiry.binding_id,
        expiry.generation,
    );
    let outages = &expiry
        .host
        .inner
        .mcp_host
        .server_host
        .inner
        .recovery_notices;
    let shutdown = expiry.host.inner.mcp_host.shutdown_token.clone();
    let mut tasks = outages.tasks.lock().unwrap();
    if shutdown.is_cancelled() {
        return;
    }
    let Some(id) = outages.begin(&key) else {
        return;
    };
    let Some(round) = outages.rounds.lock().unwrap().get(&key).cloned() else {
        return;
    };
    let weak = Arc::downgrade(&expiry.host.inner);
    let window = expiry.tuning.max_restart_backoff;
    let mut retry = expiry.tuning.initial_restart_backoff;
    // A slow gap commit alone is not an outage. Give the recovery request
    // time to run even if persistence consumed the whole window.
    let first = (started + window).max(Instant::now() + retry);
    tasks.retain(|task| !task.is_finished());
    tasks.push(tokio::spawn(async move {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep_until(first) => {}
        }
        loop {
            let Some(inner) = weak.upgrade() else { return };
            let host = RuntimeHost { inner };
            let result = check(&host, key.clone(), id, window).await;
            drop(host);
            let delay = match result {
                Ok(None) => return,
                Ok(Some(delay)) => delay,
                Err(_) => {
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = tokio::time::sleep(retry) => {},
                    }
                    retry = (retry * 2).min(window);
                    continue;
                }
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(delay) => {},
                _ = round.changed.notified() => {},
            }
        }
    }));
}

async fn check(
    host: &RuntimeHost,
    key: Key,
    id: uuid::Uuid,
    window: Duration,
) -> anyhow::Result<Option<Duration>> {
    let runtime = host.clone();
    host.with_inbox(move |store| {
        let path = persisted_config_path(&runtime.config().home_dir);
        with_persisted_config_read_lock(&path, || {
            let notices = &runtime.inner.mcp_host.server_host.inner.recovery_notices;
            let remove = || {
                let mut rounds = notices.rounds.lock().unwrap();
                if rounds.get(&key).is_some_and(|r| r.id == id) {
                    rounds.remove(&key);
                }
                Ok(None)
            };
            let snapshot = notices.rounds.lock().unwrap().get(&key).cloned();
            let Some(round) = snapshot.filter(|r| r.id == id) else {
                return Ok(None);
            };
            if let Some(since) = round.online {
                if since.elapsed() < window {
                    return Ok(Some(window.saturating_sub(since.elapsed())));
                }
                return remove();
            }
            let Some(binding) = store.get_binding(&key.owner, &key.id)?.filter(|b| {
                b.generation == key.generation
                    && matches!(
                        b.spec.status,
                        BindingStatus::Active | BindingStatus::Degraded
                    )
            }) else {
                return remove();
            };
            let config = binding.spec.config;
            let Ok(sub) = serde_json::from_value::<PersistedMcpSubscriptionConfig>(config.clone())
            else {
                return remove();
            };
            let now = Utc::now();
            let authorized = match authorize_subscription(&runtime, &key.owner, &sub) {
                Ok(_) => true,
                Err(AuthorizationError::Revoked(_)) => false,
                Err(AuthorizationError::Unavailable) => {
                    return Err(InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE))
                }
            };
            if !authorized
                || sub.expires_at.is_some_and(|ttl| ttl <= now)
                || !effective_exclusive_push_admission(&runtime).allows_telegram()
            {
                return remove();
            }
            let scope = BindingScope {
                owner_agent_id: &key.owner,
                binding_id: &key.id,
                generation: key.generation,
            };
            // The worker may still be publishing an /active commit or
            // persisting a subsequent disconnect. Neither ends the round.
            if round.delivered || binding.spec.status == BindingStatus::Active {
                return Ok(Some(window));
            }
            // Ledger writes, including activation and business commits, are
            // serialized by with_inbox. Never hold the rounds lock across IO.
            if runtime.inner.mcp_host.shutdown_token.is_cancelled()
                || !notices
                    .rounds
                    .lock()
                    .unwrap()
                    .get(&key)
                    .is_some_and(|r| r.id == id && r.online.is_none() && !r.delivered)
            {
                return Ok(Some(window));
            }
            match store.ingest_mcp_outage_if_current(scope, &config, &id.to_string(), now)? {
                Some(receipt) => {
                    if let Some(round) = notices
                        .rounds
                        .lock()
                        .unwrap()
                        .get_mut(&key)
                        .filter(|r| r.id == id)
                    {
                        round.delivered = true;
                    }
                    if matches!(receipt, Receipt::Inserted(_)) {
                        runtime.notify_inbox_wake();
                    }
                    Ok(Some(window))
                }
                None => Ok(Some(window)),
            }
        })
        .map_err(|_| InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE))?
    })
    .await
}
