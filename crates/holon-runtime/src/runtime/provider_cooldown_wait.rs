//! Turn-local provider cooldown wait sub-state (#3772, option A).
//!
//! The wait is an in-memory sub-state of the active execution: it is
//! queryable through agent summaries and announced through
//! `agent_state_changed` events, but it is not a terminal state, creates no
//! scheduling wake, never calls the model, and is never persisted, so a
//! restart cannot surface a stale wait.
//!
//! Writers serialize through the runtime mutation owner, but keep the wait
//! in `RuntimeInner.provider_cooldown_wait`, outside the durable State/source
//! root. Query and event payloads project the slot without mutating acknowledged
//! State. The slot's standard mutex is released before awaiting audit I/O.

use super::RuntimeHandle;
use crate::runtime_db::provider_admission::ProviderCooldownCause;
use crate::runtime_event::RuntimeEventKind;
use crate::types::{
    AgentStateChangedEvent, AuditEvent, ProviderCooldownCauseSummary, ProviderCooldownRetryAfter,
    ProviderCooldownRetryAfterSource, ProviderCooldownWait, ProviderCooldownWaitEndOutcome,
    ProviderCooldownWaitEnded,
};
use anyhow::Result;
use chrono::{DateTime, Utc};

pub(super) fn cooldown_cause_summary(cause: ProviderCooldownCause) -> ProviderCooldownCauseSummary {
    let details_available = cause.details_available;
    let retry_after = cause.server_not_before.map(|deadline| {
        let seconds = (deadline - cause.occurred_at)
            .num_seconds()
            .try_into()
            .ok()
            .filter(|seconds| *seconds > 0);
        ProviderCooldownRetryAfter {
            source: ProviderCooldownRetryAfterSource::ServerHeader,
            seconds,
            policy: None,
        }
    });
    ProviderCooldownCauseSummary {
        failure_kind: Some(cause.failure_kind),
        http_status: cause.http_status,
        occurred_at: Some(cause.occurred_at),
        retry_after,
        incident_id: cause.incident_id,
        // Stable reason code; user-facing text is localized by clients.
        detail_unavailable_reason: (!details_available)
            .then(|| "cause_details_unavailable".to_string()),
    }
}

impl RuntimeHandle {
    /// Project only committed parking. Never install it in the active turn
    /// slot: the scheduler already owns this wake, including across restart.
    pub(super) fn parked_provider_wait(
        &self,
        state: &crate::types::AgentState,
    ) -> Option<ProviderCooldownWait> {
        let (not_before, started_at) = self
            .inner
            .runtime_db
            .provider_queue_wait(&state.id)
            .ok()??;
        Some(ProviderCooldownWait {
            turn_id: None,
            turn_index: state.turn_index,
            attempt_id: None,
            model: None,
            started_at,
            not_before,
            cause: ProviderCooldownCauseSummary {
                retry_after: Some(ProviderCooldownRetryAfter {
                    source: ProviderCooldownRetryAfterSource::LocalBackoff,
                    seconds: None,
                    policy: Some("queue_parked".into()),
                }),
                ..Default::default()
            },
        })
    }

    /// Record that the active execution began locally waiting for a shared
    /// provider cooldown deadline. Emits one `agent_state_changed` event when
    /// the visible state changes; identical repeats emit nothing.
    pub async fn begin_provider_cooldown_wait(&self, wait: ProviderCooldownWait) -> Result<()> {
        let mut guard = self.begin_mutation().await?;
        let event = {
            let mut current = self
                .inner
                .provider_cooldown_wait
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if current.as_ref() == Some(&wait) {
                return Ok(());
            }
            *current = Some(wait);
            let mut event = AgentStateChangedEvent::from_state(&guard.state);
            event.provider_cooldown_wait = current.clone();
            event
        };
        guard
            .append_original_audit_event(AuditEvent::typed(
                RuntimeEventKind::AgentStateChanged,
                &event,
            )?)
            .await
    }

    /// Update the authoritative deadline of the active wait (cooldown
    /// extension) and optionally refresh its cause summary. Returns false
    /// when no wait is active; unchanged updates emit no event.
    pub async fn extend_provider_cooldown_wait(
        &self,
        not_before: DateTime<Utc>,
        cause: Option<ProviderCooldownCauseSummary>,
    ) -> Result<bool> {
        let mut guard = self.begin_mutation().await?;
        let event = {
            let mut current = self
                .inner
                .provider_cooldown_wait
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(wait) = current.as_mut() else {
                return Ok(false);
            };
            if wait.not_before == not_before
                && cause.as_ref().is_none_or(|cause| cause == &wait.cause)
            {
                return Ok(true);
            }
            wait.not_before = not_before;
            if let Some(cause) = cause {
                wait.cause = cause;
            }
            let mut event = AgentStateChangedEvent::from_state(&guard.state);
            event.provider_cooldown_wait = current.clone();
            event
        };
        guard
            .append_original_audit_event(AuditEvent::typed(
                RuntimeEventKind::AgentStateChanged,
                &event,
            )?)
            .await?;
        Ok(true)
    }

    /// Clear the active wait and emit its final transition with `outcome`.
    /// Returns false when no wait was active.
    pub async fn end_provider_cooldown_wait(
        &self,
        outcome: ProviderCooldownWaitEndOutcome,
    ) -> Result<bool> {
        let mut guard = self.begin_mutation().await?;
        let event = {
            let mut current = self
                .inner
                .provider_cooldown_wait
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(wait) = current.take() else {
                return Ok(false);
            };
            let mut event = AgentStateChangedEvent::from_state(&guard.state);
            event.provider_cooldown_wait = None;
            event.provider_cooldown_wait_ended = Some(ProviderCooldownWaitEnded {
                outcome,
                turn_id: wait.turn_id,
                ended_at: self.now(),
            });
            event
        };
        guard
            .append_original_audit_event(AuditEvent::typed(
                RuntimeEventKind::AgentStateChanged,
                &event,
            )?)
            .await?;
        Ok(true)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
