//! A rejected cursor is a compare-and-set against this stream's progress.
//! Never reload a newer checkpoint to decide what to invalidate.

use super::*;
use crate::mcp::subscriptions::{authorize_subscription, AuthorizationError};
use holon_config::{persisted_config_path, with_persisted_config_read_lock};
use holon_inbox::BindingScope;

pub(super) struct Expiry<'a> {
    pub host: &'a RuntimeHost,
    pub tuning: &'a ServerHostTuning,
    pub binding_id: &'a str,
    pub generation: u64,
    pub subscription: &'a PersistedMcpSubscriptionConfig,
    pub fence: StreamFence,
    pub checkpoint: Option<String>,
}

fn permits_rebase(
    source: Option<ExclusivePushSourceKind>,
    term: Option<&StructuredStreamTermination>,
) -> bool {
    use ExclusivePushSourceKind::{Feishu, Telegram};
    use StructuredStreamErrorCode::{CursorExpired, OutOfWindow};
    use StructuredStreamErrorScope::{Stream, Subscription};
    matches!(
        (source, term.map(|t| (t.code, t.scope))),
        (
            Some(Telegram),
            Some((CursorExpired, Some(Stream | Subscription)))
        ) | (
            Some(Feishu),
            Some((CursorExpired | OutOfWindow, Some(Stream)))
        )
    )
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

impl Expiry<'_> {
    /// The fence is created only after identity, admission and descriptor
    /// validation. Never infer eligibility from the plugin name or old gaps.
    pub async fn recover(
        &self,
        term: Option<&StructuredStreamTermination>,
        had_baseline: bool,
        restart: &mut Duration,
    ) -> bool {
        let started = tokio::time::Instant::now();
        let allow = had_baseline && permits_rebase(self.fence.exclusive_source, term);
        let mut delay = self.tuning.initial_restart_backoff;
        let expires_at = self.subscription.expires_at;
        let cancel = &self.fence.cancel;
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            if expires_at.is_some_and(|ttl| ttl <= Utc::now()) {
                retire_subscription(
                    self.host,
                    &self.fence.owner_agent_id,
                    self.binding_id,
                    self.generation,
                    Some(BindingStopReason::Expired),
                    None,
                )
                .await;
                return false;
            }
            let save_gap = match &self.tuning.gap_persist_hook {
                Some(hook) => hook
                    .before_persist_gap(self.binding_id, "CURSOR_EXPIRED")
                    .await
                    .is_ok(),
                None => true,
            };
            match self.persist(allow, save_gap).await {
                Ok(false) => return false,
                Ok(true) if save_gap => break,
                Ok(true) => {}
                Err(
                    InboxError::Storage(_)
                    | InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE),
                ) => {
                    // Best effort, guarded exactly like the gap commit. Never
                    // open a stream until the full transaction succeeds.
                    if matches!(self.persist(allow, false).await, Ok(false)) {
                        return false;
                    }
                }
                Err(_) => return false,
            }
            if sleep_or_cancel(delay, expires_at, cancel).await {
                return false;
            }
            delay = (delay * 2).min(self.tuning.max_restart_backoff);
        }
        if !allow {
            return false;
        }
        if self.fence.exclusive_source == Some(ExclusivePushSourceKind::Telegram) {
            recovery_notice::monitor(self, started);
        }
        if sleep_or_cancel(*restart, expires_at, cancel).await {
            return false;
        }
        *restart = (*restart * 2).min(self.tuning.max_restart_backoff);
        true
    }

    async fn persist(&self, allow: bool, save_gap: bool) -> Result<bool, holon_inbox::InboxError> {
        let host = self.host.clone();
        let fence = self.fence.clone();
        let binding_id = self.binding_id.to_owned();
        let generation = self.generation;
        let subscription = self.subscription.clone();
        let expected = self.checkpoint.clone();
        self.host
            .with_inbox(move |store| {
                let scope = BindingScope {
                    owner_agent_id: &fence.owner_agent_id,
                    binding_id: &binding_id,
                    generation,
                };
                let path = persisted_config_path(&host.config().home_dir);
                // Preserve typed fence/stale-generation errors through with_inbox;
                // only ledger access and lock failures are transient.
                let locked =
                    with_persisted_config_read_lock(&path, || -> Result<bool, InboxError> {
                        let installation = match authorize_subscription(
                            &host,
                            &fence.owner_agent_id,
                            &subscription,
                        ) {
                            Ok(installation) => installation,
                            Err(AuthorizationError::Revoked(_)) => return Ok(false),
                            Err(AuthorizationError::Unavailable) => {
                                return Err(InboxError::Invalid(
                                    super::super::AUTHORIZATION_UNAVAILABLE,
                                ))
                            }
                        };
                        let _guards = fence.lock_identity(&host, &installation)?;
                        store.record_mcp_cursor_expiry_if_current(
                            scope,
                            &fence.config,
                            expected.as_deref(),
                            allow,
                            save_gap,
                            || {
                                !fence.cancel.is_cancelled()
                                    && fence.liveness.is_live(fence.conn_epoch)
                                    && subscription.expires_at.is_none_or(|ttl| ttl > Utc::now())
                            },
                        )
                    });
                Ok(locked.unwrap_or_else(|_| {
                    Err(InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE))
                }))
            })
            .await
            .map_err(|_| InboxError::Invalid(super::super::AUTHORIZATION_UNAVAILABLE))?
    }
}
