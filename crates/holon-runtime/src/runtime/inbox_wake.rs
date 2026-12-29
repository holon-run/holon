//! Inbox acceptance and emission share a single durable, agent-local cursor.
use super::*;
use crate::types::InboxWakeBatch;
use holon_inbox::WakeRefresh;
use std::time::Instant;

pub(super) struct InboxAdmission {
    pub(super) batch: InboxWakeBatch,
    before_selection: bool,
}

pub(super) struct InboxSchedule {
    normal_due: AtomicBool,
    diagnostics: std::sync::Mutex<std::collections::BTreeMap<&'static str, Instant>>,
}

impl InboxSchedule {
    pub(super) fn new(state: &AgentState) -> Self {
        Self {
            // After recovery we may owe one Normal. Never infer progress
            // from the age or latest acceptance time of the pending batch.
            normal_due: AtomicBool::new(state.inbox_wake.as_ref().is_some_and(|b| b.after > 0)),
            diagnostics: Default::default(),
        }
    }

    pub(super) fn dispatched(&self, message: &MessageEnvelope) {
        if message.priority == Priority::Normal {
            self.normal_due.store(false, Ordering::SeqCst);
        } else if is_inbox_tick(message) {
            self.normal_due.store(true, Ordering::SeqCst);
        }
    }

    fn deferred(&self, reason: &'static str) {
        let mut last = self.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
        if last
            .get(reason)
            .is_some_and(|at| at.elapsed().as_secs() < 30)
        {
            return;
        }
        last.insert(reason, Instant::now());
        tracing::info!(reason, "inbox wake deferred");
    }
}

// Recognition can only withhold a slot. It never grants admission.
fn is_inbox_tick(message: &MessageEnvelope) -> bool {
    message.kind == MessageKind::SystemTick
        && message.authority_class == AuthorityClass::RuntimeInstruction
        && matches!(&message.origin, MessageOrigin::System { subsystem } if subsystem == "wake_hint")
        && message
            .metadata
            .as_ref()
            .and_then(|m| m.pointer("/wake_hint/idempotency_key"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|key| key.starts_with("inbox:"))
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static REFRESH_BARRIER: Arc<tokio::sync::Barrier>;
}

impl RuntimeHandle {
    fn inbox_ready(&self, state: &AgentState, batch: &InboxWakeBatch) -> bool {
        let schedule = &self.inner.inbox_schedule;
        if state.pending_inbox_wake() != Some(batch) {
            schedule.deferred("version_changed");
            return false;
        }
        if state.current_run_id.is_some()
            || state.projection_recovery_pause.is_some()
            || self.inner.shutdown_requested.load(Ordering::SeqCst)
            || !self.accepts_execution_admission()
            || !matches!(
                state.status,
                AgentStatus::Booting | AgentStatus::AwakeIdle | AgentStatus::Asleep
            )
        {
            schedule.deferred("in_flight_or_paused");
            return false;
        }
        !batch.retry_at.is_some_and(|at| at > self.now())
    }

    pub(super) fn accepts_inbox_tick(
        &self,
        guard: &state_mutation::RuntimeMutation,
        waiting: &scheduler_executor::WaitingReplyQueue,
        admission: &InboxAdmission,
    ) -> Result<bool> {
        use crate::runtime_db::queue_source::PendingSourceRead;
        if !self.inbox_ready(&guard.state, &admission.batch) || !waiting.is_current(guard)? {
            return Ok(false);
        }
        let schedule = &self.inner.inbox_schedule;
        if !admission.before_selection && waiting.has_eligible_input(guard) {
            schedule.deferred("queue_yield");
            return Ok(false);
        }
        for entry in guard.queue.selections() {
            if entry.priority == Priority::Normal
                && schedule.normal_due.load(Ordering::SeqCst)
                && !waiting.ids.contains(&entry.id)
            {
                schedule.deferred("normal_due");
                return Ok(false);
            }
            if entry.priority == Priority::Next {
                // Restored queue selections need not retain the envelope.
                if let PendingSourceRead::Verified(source) = self
                    .inner
                    .runtime_db
                    .selected_pending_source(&guard.input_evidence_scope(), &entry.id)?
                {
                    if is_inbox_tick(&source.message) {
                        schedule.deferred("tick_queued");
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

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
            self.inner.inbox_schedule.deferred("coalesced");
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
        self.try_emit_inbox_wake(waiting, false).await
    }

    pub(super) async fn emit_inbox_before_selection(
        &self,
        waiting: &scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        self.try_emit_inbox_wake(waiting, true).await
    }

    async fn try_emit_inbox_wake(
        &self,
        waiting: &scheduler_executor::WaitingReplyQueue,
        before_selection: bool,
    ) -> Result<bool> {
        let (owner, batch) = {
            let guard = self.inner.agent.lock().await;
            let Some(batch) = guard.state.pending_inbox_wake() else {
                return Ok(false);
            };
            if !self.inbox_ready(&guard.state, batch) {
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
        if !self.inbox_ready(&guard.state, &batch) || !waiting.is_current(&guard)? {
            return Ok(false);
        }
        let cursor = guard.state.inbox_wake.as_mut().expect("verified batch");
        let pending = match refreshed {
            Ok(WakeRefresh::Ready(pending)) => pending,
            result => {
                let (kind, first_unproven) = if result.is_err() {
                    self.inner.inbox_schedule.deferred("refresh_failed");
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
        let inbox = Box::new(InboxAdmission {
            batch,
            before_selection,
        });
        if !self.accepts_inbox_tick(&guard, waiting, &inbox)? {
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
            inbox: Some(inbox),
        };
        if self
            .emit_system_tick_from_wake_hint_with_replies(&pending, None, &admission)
            .await?
        {
            self.append_scheduler_decision(&decision).await?;
            return Ok(true);
        }
        Ok(false)
    }
}
