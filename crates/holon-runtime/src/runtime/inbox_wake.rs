//! Inbox acceptance and emission share a single durable, agent-local cursor.
use super::*;
use crate::types::InboxWakeBatch;
use holon_inbox::WakeRefresh;

#[cfg(test)]
tokio::task_local! {
    pub(super) static REFRESH_BARRIER: Arc<tokio::sync::Barrier>;
}

impl RuntimeHandle {
    pub(crate) async fn submit_inbox_wake(
        &self,
        owner: &str,
        mut batch: InboxWakeBatch,
    ) -> Result<WakeDisposition> {
        let _admission = self.execution_admission_lease()?;
        scheduler_executor::SchedulerDecisionExecutor::new(self)
            .reconcile_stale_run_projection(
                scheduler_executor::StaleRunProjectionBoundary::WakeHintSubmission,
            )
            .await?;
        let mut guard = self.begin_mutation().await?;
        anyhow::ensure!(owner == guard.state.id, "inbox wake owner mismatch");
        let disposition = match guard.state.status {
            AgentStatus::Stopped => WakeDisposition::Ignored,
            AgentStatus::Booting | AgentStatus::Asleep | AgentStatus::AwakeIdle
                if guard.queue.is_empty() =>
            {
                WakeDisposition::Triggered
            }
            _ => WakeDisposition::Coalesced,
        };
        if !matches!(disposition, WakeDisposition::Ignored) {
            if let Some(old) = guard
                .state
                .inbox_wake
                .as_deref()
                .filter(|old| old.instance == batch.instance)
            {
                if old.through >= batch.through {
                    // Replay between runtime commit and bridge discharge.
                    if old.after < old.through {
                        self.inner.notify.notify_one();
                    }
                    return Ok(WakeDisposition::Coalesced);
                }
                // Never re-open already emitted positions on discharge replay.
                // An outstanding batch keeps its original lower bound.
                batch.after = if old.after < old.through {
                    old.after
                } else {
                    old.through.max(batch.after)
                };
                batch.retry_at = old.retry_at;
                batch.attempts = old.attempts;
            }
            guard.state.inbox_wake = Some(Box::new(batch.clone()));
            guard.persist_state(&self.inner.storage).await?;
        }
        drop(guard);
        if matches!(disposition, WakeDisposition::Coalesced) {
            self.inner.notify.notify_one();
        }
        let kind = match disposition {
            WakeDisposition::Ignored => "wake_hint_ignored",
            WakeDisposition::Triggered => "wake_hint_triggered",
            WakeDisposition::Coalesced => "wake_hint_coalesced",
        };
        self.append_original_audit_event(AuditEvent::legacy(
            kind,
            serde_json::json!({
                "agent_id": owner, "source": "inbox_wake_bridge", "inbox_batch": batch
            }),
        ))
        .await?;
        if matches!(disposition, WakeDisposition::Triggered) {
            self.emit_pending_inbox_wake(&Default::default()).await?;
        }
        Ok(disposition)
    }

    /// Run before ordinary idle selection, including on immediate submission
    /// and bootstrap. No owner reservation survives the cross-store read.
    pub(super) async fn emit_pending_inbox_wake(
        &self,
        waiting: &scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        loop {
            let (owner, batch) = {
                let guard = self.inner.agent.lock().await;
                let Some(batch) = guard.state.pending_inbox_wake() else {
                    return Ok(false);
                };
                if batch.retry_at.is_some_and(|at| at > self.now())
                    || guard.state.current_run_id.is_some()
                    || guard.state.projection_recovery_pause.is_some()
                    || !matches!(
                        guard.state.status,
                        AgentStatus::Booting | AgentStatus::AwakeIdle | AgentStatus::Asleep
                    )
                {
                    return Ok(false);
                }
                (guard.state.id.clone(), batch.clone())
            };
            let refreshed = match self.inner.host_bridge.as_ref() {
                Some(bridge) => bridge.refresh_inbox_wake(owner, &batch).await,
                None => Err(anyhow::anyhow!("inbox bridge unavailable")),
            };
            #[cfg(test)]
            if let Ok(barrier) = REFRESH_BARRIER.try_with(Arc::clone) {
                barrier.wait().await;
                barrier.wait().await;
            }
            let mut guard = self.begin_mutation().await?;
            if guard.state.pending_inbox_wake() != Some(&batch) {
                continue;
            }
            let cursor = guard.state.inbox_wake.as_mut().expect("verified batch");
            let pending = match refreshed {
                Ok(WakeRefresh::Ready(pending)) => pending,
                result => {
                    let (kind, first_unproven) = if let Err(error) = result {
                        tracing::warn!(%error, "inbox wake refresh deferred");
                        cursor.retry_at = Some(
                            self.now() + RuntimeHostBridge::inbox_refresh_backoff(cursor.attempts),
                        );
                        cursor.attempts = cursor.attempts.saturating_add(1);
                        ("wake_hint_refresh_deferred", None)
                    } else if let Ok(WakeRefresh::LegacyUnproven { first_position }) = result {
                        cursor.settle();
                        ("wake_hint_legacy_unproven", Some(first_position))
                    } else {
                        cursor.settle();
                        ("wake_hint_dropped_stale", None)
                    };
                    let retry_at = cursor.retry_at;
                    guard.persist_state_with_audit(AuditEvent::legacy(kind, serde_json::json!({
                        "source": "inbox_wake_bridge", "inbox_batch": batch, "retry_at": retry_at,
                        "first_unproven_position": first_unproven
                    }))).await?;
                    drop(guard);
                    self.inner.notify.notify_one();
                    return Ok(false);
                }
            };
            if !guard.accepts_ordinary_scheduler_preparation()
                || !waiting.is_current(&guard)?
                || waiting.has_eligible_input(&guard)
            {
                return Ok(false);
            }
            let mut read = guard
                .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
                .await?;
            drop(guard);
            read.projection.queue_len = 0;
            // The version check and atomic cursor settlement replace the
            // ordinary hint's bounded recent-message scan.
            let decision = scheduler::decide_next_action(
                &read.projection,
                scheduler::SchedulerBoundary::IdleTick,
                scheduler::SchedulerInput::IdleSignal(scheduler::SchedulerIdleSignal::WakeHint {
                    pending: &pending,
                    duplicate: None,
                }),
            );
            if !matches!(
                decision.kind,
                scheduler::SchedulerDecisionKind::EmitSystemTick
            ) {
                return Ok(false);
            }
            let admission = scheduler_executor::WaitingReplyQueue {
                ids: waiting.ids.clone(),
                token: waiting.token.clone(),
                inbox: Some(Box::new(batch.clone())),
            };
            if self
                .emit_system_tick_from_wake_hint_with_replies(
                    &pending,
                    decision.work_item_id.as_deref(),
                    &admission,
                )
                .await?
            {
                self.append_scheduler_decision(&decision).await?;
                return Ok(true);
            }
            if self.inner.agent.lock().await.state.pending_inbox_wake() == Some(&batch) {
                return Ok(false);
            }
        }
    }
}
