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
pub(super) struct Outages(StdMutex<HashMap<Key, Incident>>);

struct Incident {
    id: uuid::Uuid,
    online: Option<Instant>,
    delivered: bool,
}

impl Outages {
    fn begin(&self, key: &Key) -> Option<uuid::Uuid> {
        let mut rounds = self.0.lock().unwrap();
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
            },
        );
        Some(id)
    }

    pub fn online(&self, key: &Key) {
        if let Some(round) = self.0.lock().unwrap().get_mut(key) {
            round.online.get_or_insert_with(Instant::now);
        }
    }

    pub fn progress(&self, key: &Key) {
        self.0.lock().unwrap().remove(key);
    }

    pub fn disconnected(&self, key: &Key, window: Duration) -> bool {
        let mut rounds = self.0.lock().unwrap();
        if let Some(round) = rounds.get_mut(key) {
            if round.online.take().is_some_and(|t| t.elapsed() >= window) {
                rounds.remove(key);
            } else {
                return true;
            }
        }
        false
    }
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
    let Some(id) = outages.begin(&key) else {
        return;
    };
    let weak = Arc::downgrade(&expiry.host.inner);
    let sub = expiry.subscription.clone();
    let config = expiry.fence.config.clone();
    let window = expiry.tuning.max_restart_backoff;
    let mut retry = expiry.tuning.initial_restart_backoff;
    // A slow gap commit alone is not an outage. Give the recovery request
    // time to run even if persistence consumed the whole window.
    let first = (started + window).max(Instant::now() + retry);
    tokio::spawn(async move {
        tokio::time::sleep_until(first).await;
        loop {
            let Some(inner) = weak.upgrade() else { return };
            let host = RuntimeHost { inner };
            let result = check(&host, key.clone(), id, sub.clone(), config.clone(), window).await;
            drop(host);
            match result {
                Ok(None) => return,
                Ok(Some(delay)) => tokio::time::sleep(delay).await,
                Err(_) => {
                    tokio::time::sleep(retry).await;
                    retry = (retry * 2).min(window);
                }
            }
        }
    });
}

async fn check(
    host: &RuntimeHost,
    key: Key,
    id: uuid::Uuid,
    sub: PersistedMcpSubscriptionConfig,
    config: Value,
    window: Duration,
) -> anyhow::Result<Option<Duration>> {
    let runtime = host.clone();
    host.with_inbox(move |store| {
        let path = persisted_config_path(&runtime.config().home_dir);
        with_persisted_config_read_lock(&path, || {
            let notices = &runtime.inner.mcp_host.server_host.inner.recovery_notices;
            let mut rounds = notices.0.lock().unwrap();
            let Some(round) = rounds.get_mut(&key).filter(|r| r.id == id) else {
                return Ok(None);
            };
            if let Some(since) = round.online {
                if since.elapsed() < window {
                    return Ok(Some(window.saturating_sub(since.elapsed())));
                }
                rounds.remove(&key);
                return Ok(None);
            }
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
                rounds.remove(&key);
                return Ok(None);
            }
            let scope = BindingScope {
                owner_agent_id: &key.owner,
                binding_id: &key.id,
                generation: key.generation,
            };
            let Some(binding) = store.get_binding(&key.owner, &key.id)?.filter(|b| {
                b.generation == key.generation
                    && b.spec.config == config
                    && matches!(
                        b.spec.status,
                        BindingStatus::Active | BindingStatus::Degraded
                    )
            }) else {
                rounds.remove(&key);
                return Ok(None);
            };
            // The worker may still be publishing an /active commit or
            // persisting a subsequent disconnect. Neither ends the round.
            if round.delivered || binding.spec.status == BindingStatus::Active {
                return Ok(Some(window));
            }
            match store.ingest_mcp_outage_if_current(scope, &config, &id.to_string(), now)? {
                Some(receipt) => {
                    round.delivered = true;
                    if matches!(receipt, Receipt::Inserted(_)) {
                        runtime.notify_inbox_wake();
                    }
                    Ok(Some(window))
                }
                None => {
                    rounds.remove(&key);
                    Ok(None)
                }
            }
        })
        .map_err(|_| InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE))?
    })
    .await
}
