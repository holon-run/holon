//! Inbox wake bridge: drives committed inbox entries into RuntimeHandle
//! wake admission. The bridge is event-notified on inbound webhook commits
//! and periodically sweeps for quiet-window deadlines, retry backoff, and
//! undischarged watermarks left behind by a crash before shutdown.

use super::*;
use crate::ingress::WakeHint;
use holon_inbox::DueWake;

const INBOX_WAKE_SWEEP_INTERVAL: Duration = Duration::from_millis(250);
const INBOX_WAKE_ERROR_DELAY: Duration = Duration::from_secs(2);
const INBOX_WAKE_MAX_BACKOFF: Duration = Duration::from_secs(300);
const INBOX_WAKE_ERROR_TEXT_LIMIT: usize = 200;

impl RuntimeHost {
    /// Spawn the background inbox wake bridge. Cancelled during graceful
    /// shutdown; safe to call from a runtime-less context (no-op).
    pub fn spawn_inbox_wake_bridge(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::debug!("inbox wake bridge not spawned: no Tokio runtime");
            return;
        }
        let mut bridge = self.inner.inbox_wake_handle.lock().unwrap();
        if bridge.is_some() {
            return;
        }
        let host = self.clone();
        *bridge = Some(tokio::spawn(async move {
            host.run_inbox_wake_bridge().await;
        }));
    }

    /// Wake the bridge immediately after an inbound webhook commit. The
    /// periodic sweep alone would still deliver, just later.
    pub fn notify_inbox_wake(&self) {
        self.inner.inbox_wake_notify.notify_one();
    }

    /// Stop the bridge and wait for its current sweep to finish.
    pub async fn shutdown_inbox_wake_bridge(&self) {
        self.inner.inbox_wake_token.cancel();
        let bridge = self.inner.inbox_wake_handle.lock().unwrap().take();
        if let Some(bridge) = bridge {
            let _ = bridge.await;
        }
    }

    async fn run_inbox_wake_bridge(self) {
        let mut sweep = tokio::time::interval(INBOX_WAKE_SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick completes immediately; consume it so startup replay
        // happens through the same sweep path instead of a duplicate pass.
        sweep.tick().await;
        loop {
            tokio::select! {
                _ = self.inner.inbox_wake_token.cancelled() => break,
                _ = self.inner.inbox_wake_notify.notified() => {}
                _ = sweep.tick() => {}
            }
            if let Err(error) = self.inbox_wake_sweep().await {
                warn!(%error, "inbox wake bridge sweep failed");
                tokio::time::sleep(INBOX_WAKE_ERROR_DELAY).await;
            }
        }
    }

    async fn inbox_wake_sweep(&self) -> Result<()> {
        let due = self
            .with_inbox(|store| store.list_due_agent_wakes(Utc::now()))
            .await?;
        for wake in due {
            self.deliver_inbox_wake(wake).await;
        }
        Ok(())
    }

    /// Deliver one due wake: submit a merged, self-describing wake hint and
    /// discharge the watermark, or record a sanitized failure with backoff.
    /// Coalesced and ignored hints still discharge: the entries stay
    /// readable and a fresh event will wake the agent again.
    async fn deliver_inbox_wake(&self, wake: DueWake) {
        let owner = wake.owner_agent_id.clone();
        match self.deliver_inbox_wake_hint(&wake).await {
            Ok(_) => {
                let through_position = wake.through_position;
                if let Err(error) = self
                    .with_inbox(move |store| {
                        store.mark_wake_discharged(&owner, through_position, Utc::now())
                    })
                    .await
                {
                    warn!(%error, "inbox wake discharge failed");
                }
            }
            Err(error) => {
                let attempts = self
                    .with_inbox({
                        let owner = owner.clone();
                        move |store| {
                            store
                                .agent_status(&owner)
                                .map(|status| status.wake_attempts)
                        }
                    })
                    .await
                    .unwrap_or(0);
                let backoff = inbox_wake_backoff(attempts);
                let next_retry_at = Utc::now()
                    + chrono::Duration::from_std(backoff).unwrap_or(chrono::Duration::MAX);
                let sanitized = sanitize_wake_error(&error);
                warn!(
                    owner = %owner,
                    error = %sanitized,
                    backoff_ms = backoff.as_millis() as u64,
                    "inbox wake delivery failed"
                );
                if let Err(record_error) = self
                    .with_inbox(move |store| {
                        store.record_wake_failure(&owner, &sanitized, next_retry_at, Utc::now())
                    })
                    .await
                {
                    warn!(%record_error, "inbox wake failure could not be recorded");
                }
            }
        }
    }

    /// Activate the target agent and submit one merged wake hint. The body is
    /// self-describing so the agent can act without any embedded docs.
    async fn deliver_inbox_wake_hint(&self, wake: &DueWake) -> Result<()> {
        let owner = wake.owner_agent_id.clone();
        let unread = self
            .with_inbox({
                let owner = owner.clone();
                move |store| store.agent_status(&owner).map(|status| status.unread_count)
            })
            .await?;
        let runtime = self
            .get_operator_agent(&owner)
            .await
            .map_err(|error| anyhow!("target agent unavailable: {error:?}"))?;
        let reason = format!(
            "inbox wake: {unread} unacknowledged inbox entries through position {}",
            wake.through_position
        );
        let body = format!(
            "The event inbox has {unread} unacknowledged entries through position {}.\n\
             Read them with `holon inbox read --agent {owner}` and acknowledge with \
             `holon inbox ack --agent {owner} --through {}`.",
            wake.through_position, wake.through_position
        );
        runtime
            .submit_wake_hint(WakeHint {
                agent_id: owner,
                reason,
                description: None,
                source: Some("inbox_wake_bridge".into()),
                scope: None,
                external_trigger_id: None,
                resource: None,
                body: Some(MessageBody::Text { text: body }),
                content_type: Some("text/plain".into()),
                correlation_id: None,
                causation_id: None,
            })
            .await?;
        tracing::debug!("inbox wake hint submitted");
        Ok(())
    }
}

fn inbox_wake_backoff(attempts: u64) -> Duration {
    let shift = attempts.min(16) as u32;
    INBOX_WAKE_ERROR_DELAY
        .saturating_mul(1u32 << shift)
        .min(INBOX_WAKE_MAX_BACKOFF)
}

fn sanitize_wake_error(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    // Disposition codes and agent IDs are fine to persist; trim everything
    // else to a bounded length so the ledger stays small.
    text.chars().take(INBOX_WAKE_ERROR_TEXT_LIMIT).collect()
}
