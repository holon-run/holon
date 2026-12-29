use super::*;
use crate::types::BriefKind;

const CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT: usize = 512;
const QUEUED_AVAILABLE_NO_PROGRESS_LIMIT: usize = 5;

#[derive(Debug, Clone)]
enum QueuedAvailableRetryStatus {
    Ready,
    Backoff {
        message_id: String,
        attempts: usize,
        retry_at: chrono::DateTime<chrono::Utc>,
        episode_key: String,
    },
    Exhausted {
        message_id: String,
        attempts: usize,
        episode_key: String,
    },
}

struct QueuedAvailableRetryAttempt {
    message_id: String,
    attempts: usize,
    retry_at: chrono::DateTime<chrono::Utc>,
    episode_key: String,
}

#[derive(Debug, Clone)]
enum IdleTickTrigger {
    WorkQueueActive(crate::types::WorkItemRecord, Option<u64>),
    WorkQueueQueued(crate::types::WorkItemRecord, Option<u64>),
    WakeHint(PendingWakeHint),
}

fn filter_idle_tick_projection(
    state: &crate::types::AgentState,
    projection: &mut scheduler::SchedulerProjection,
) -> Option<PendingWakeHint> {
    if state.projection_recovery_pause.is_none() {
        return state.pending_wake_hint.clone();
    }
    let allowed = |work: &crate::types::WorkItemRecord| {
        super::workspace_recovery::is_new_agent_home_work(state, work)
    };
    if projection
        .current_work_item
        .as_ref()
        .is_some_and(|work| !allowed(work))
    {
        projection.current_work_item = None;
        projection.current_work_item_scheduling_state = None;
    }
    projection.queued_runnable_work_items.retain(allowed);
    // A standalone wake hint doesn't establish ownership of a new AgentHome
    // WorkItem. Keep it durable for the verified project switch.
    projection.pending_wake_hint = false;
    None
}

fn idle_tick_trigger_from_state(
    pending_wake_hint: Option<PendingWakeHint>,
    work_reactivation: Option<(
        crate::types::WorkItemRecord,
        crate::types::WorkReactivationMode,
        Option<u64>,
    )>,
) -> Option<IdleTickTrigger> {
    if let Some(pending) = pending_wake_hint {
        Some(IdleTickTrigger::WakeHint(pending))
    } else {
        work_reactivation.map(|(work_item, mode, generation)| match mode {
            crate::types::WorkReactivationMode::ContinueActive => {
                IdleTickTrigger::WorkQueueActive(work_item, generation)
            }
            crate::types::WorkReactivationMode::ActivateQueued => {
                IdleTickTrigger::WorkQueueQueued(work_item, generation)
            }
        })
    }
}

impl RuntimeHandle {
    pub(super) async fn arm_continue_active_suppression(&self) {
        let mut guard = self.inner.suppress_next_continue_active_tick.lock().await;
        *guard = true;
    }

    async fn take_continue_active_suppression(&self) -> bool {
        let mut guard = self.inner.suppress_next_continue_active_tick.lock().await;
        let suppressed = *guard;
        *guard = false;
        suppressed
    }

    pub(super) async fn persist_last_continuation(
        &self,
        continuation_resolution: &ContinuationResolution,
    ) -> Result<()> {
        let mut guard = self.begin_mutation().await?;
        guard.state.last_continuation = Some(continuation_resolution.clone());
        guard.persist_state(&self.inner.storage).await?;
        Ok(())
    }

    pub(super) async fn record_continuation_trigger_received(
        &self,
        message: &MessageEnvelope,
        trigger: &ContinuationTrigger,
        prior_closure: &ClosureDecision,
    ) -> Result<()> {
        self.append_original_audit_event(AuditEvent::legacy(
            "continuation_trigger_received",
            serde_json::json!({
                "agent_id": self.agent_id().await?,
                "message_id": message.id,
                "trigger_kind": trigger.kind,
                "contentful": trigger.contentful,
                "task_terminal": trigger.task_result_outcome.is_some(),
                "task_result_outcome": trigger.task_result_outcome,
                "wake_hint_source": trigger.wake_hint_source,
                "prior_closure_outcome": prior_closure.outcome,
                "prior_waiting_reason": prior_closure.waiting_reason
            }),
        ))
        .await?;
        Ok(())
    }

    pub(super) async fn record_continuation_resolution_event(
        &self,
        message: &MessageEnvelope,
        continuation_resolution: &ContinuationResolution,
    ) -> Result<()> {
        self.append_original_audit_event(AuditEvent::legacy(
            "continuation_resolved",
            serde_json::json!({
                "agent_id": self.agent_id().await?,
                "message_id": message.id,
                "resolution": continuation_resolution
            }),
        ))
        .await?;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn maybe_emit_pending_system_tick<'a>(
        &'a self,
        triggering_continuation: Option<&'a ContinuationResolution>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            self.maybe_emit_pending_system_tick_with_replies(
                triggering_continuation,
                &mut scheduler_executor::WaitingReplyQueue::default(),
            )
            .await
        })
    }

    pub(super) async fn maybe_emit_pending_system_tick_with_replies(
        &self,
        triggering_continuation: Option<&ContinuationResolution>,
        waiting: &mut scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        scheduler_executor::SchedulerDecisionExecutor::new(self)
            .reconcile_stale_run_projection(
                scheduler_executor::StaleRunProjectionBoundary::PendingSystemTick,
            )
            .await?;
        if self.emit_pending_inbox_wake(waiting).await? {
            return Ok(true);
        }
        let mut mutation = self.begin_mutation().await?;
        if !mutation.accepts_ordinary_scheduler_preparation() {
            return Ok(false);
        }
        if !waiting.is_current(&mutation)? {
            return Ok(false);
        }
        let has_input = waiting.has_eligible_input(&mutation);
        // Sleep posture may precede the original dispatch's physical settlement.
        // That dispatch still owns the pending wake and cannot consume an idle tick.
        let eligible = matches!(
            mutation.state.status,
            AgentStatus::Booting | AgentStatus::AwakeIdle | AgentStatus::Asleep
        ) && mutation.state.current_run_id.is_none()
            && !has_input;
        if !eligible {
            return Ok(false);
        }
        let mut read = mutation
            .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
            .await?;
        if !waiting.ids.is_empty() {
            waiting.token = Some(mutation.capture_published_root()?.token);
            read.projection.queue_len = 0;
        }
        let mut pending_wake_hint = filter_idle_tick_projection(&read.state, &mut read.projection);
        // A failure marker is committed with its owner generation. Ordinary
        // input and independent waits take precedence over this idle wake.
        if pending_wake_hint.is_none() {
            if let Some((work, generation, key)) = pending_wait_failure(self, &read)? {
                drop(mutation);
                return self
                    .emit_system_tick_from_work_queue_with_replies(
                        &work,
                        Some(generation),
                        "continue_active",
                        None,
                        waiting,
                        Some(&key),
                    )
                    .await;
            }
        }
        // The hook can invoke runtime APIs. Only selected owned observations,
        // never the owner reservation, survive its await.
        drop(mutation);
        let mut scheduler_projection = read.projection;
        let mut queued_retry_statuses = self
            .filter_suppressed_queued_available_work_items(&mut scheduler_projection)
            .await?;
        let async_hook = self
            .inner
            .autonomous_continuation_decision_hook
            .read()
            .await
            .clone();
        let used_async_hook = async_hook.is_some();
        let selection = if pending_wake_hint.is_some() {
            None
        } else if let Some(hook) = async_hook.as_deref() {
            scheduler::select_autonomous_continuation_with_async_hook(
                &scheduler_projection,
                Some(hook),
            )
            .await
        } else {
            scheduler::select_autonomous_continuation_with_hook(
                &scheduler_projection,
                Some(self.inner.autonomous_continuation_hook.as_ref()),
            )
        };
        if used_async_hook {
            let mut mutation = self.begin_mutation().await?;
            if !mutation.accepts_ordinary_scheduler_preparation()
                || !waiting.is_current(&mutation)?
                || (!waiting.ids.is_empty() && waiting.has_eligible_input(&mutation))
            {
                return Ok(false);
            }
            read = mutation
                .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
                .await?;
            if !waiting.ids.is_empty() {
                read.projection.queue_len = 0;
                waiting.token = Some(mutation.capture_published_root()?.token);
            }
            drop(mutation);
            pending_wake_hint = filter_idle_tick_projection(&read.state, &mut read.projection);
            scheduler_projection = read.projection;
            queued_retry_statuses = self
                .filter_suppressed_queued_available_work_items(&mut scheduler_projection)
                .await?;
        }
        if let Some(selection) = selection.as_ref() {
            if let Some(reason) = selection.fallback_reason() {
                let agent_id = self.agent_id().await?;
                let event = AuditEvent::legacy(
                    "autonomous_continuation_selection_fallback",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "reason": reason.as_str(),
                        "candidate_count": selection.candidate_count(),
                    }),
                );
                if !self.append_idle_tick_audit(event, waiting).await? {
                    return Ok(false);
                }
            }
        }
        let work_reactivation = selection
            .as_ref()
            .and_then(|selection| {
                scheduler::resolve_autonomous_continuation_work_item(
                    &scheduler_projection,
                    selection,
                )
            })
            .map(|(work_item, mode, generation)| (work_item.clone(), mode, generation));
        let trigger = idle_tick_trigger_from_state(pending_wake_hint, work_reactivation);

        let suppress_continue_active = triggering_continuation
            .is_some_and(|continuation| continuation.model_reentry)
            || self.take_continue_active_suppression().await;

        if !waiting.ids.is_empty() {
            let mutation = self.begin_mutation().await?;
            if !waiting.is_current(&mutation)? || waiting.has_eligible_input(&mutation) {
                return Ok(false);
            }
        }

        match trigger {
            Some(IdleTickTrigger::WorkQueueActive(active, generation)) => {
                let duplicate = self
                    .duplicate_continue_active_result_brief_id(&active, generation, &read.tasks)?
                    .map(scheduler::SchedulerDuplicateEvidence::ContinueActiveBrief);
                let decision = scheduler::decide_next_action(
                    &scheduler_projection,
                    scheduler::SchedulerBoundary::IdleTick,
                    scheduler::SchedulerInput::IdleSignal(
                        scheduler::SchedulerIdleSignal::ContinueActive {
                            work_item: &active,
                            work_item_generation: generation,
                            suppressed_after_model_reentry_continuation: suppress_continue_active,
                            duplicate: duplicate.clone(),
                        },
                    ),
                );
                if !matches!(
                    decision.kind,
                    scheduler::SchedulerDecisionKind::EmitSystemTick
                ) {
                    self.append_scheduler_decision(&decision).await?;
                    if let Some(scheduler::SchedulerDuplicateEvidence::ContinueActiveBrief(
                        result_brief_id,
                    )) = duplicate
                    {
                        let event = AuditEvent::legacy(
                            "system_tick_suppressed",
                            serde_json::json!({
                                "subsystem": "work_queue",
                                "reason": "no_new_signal_after_result_brief",
                                "work_item_id": active.id,
                                "result_brief_id": result_brief_id
                            }),
                        );
                        if !self.append_idle_tick_audit(event, waiting).await? {
                            return Ok(false);
                        }
                    }
                    return Ok(false);
                }
                if !self
                    .emit_system_tick_from_work_queue_with_replies(
                        &active,
                        generation,
                        "continue_active",
                        Some(&decision),
                        waiting,
                        None,
                    )
                    .await?
                {
                    return Ok(false);
                }
                Ok(true)
            }
            Some(IdleTickTrigger::WorkQueueQueued(queued, generation)) => {
                let retry_status = queued_retry_statuses
                    .remove(&queued.id)
                    .unwrap_or(QueuedAvailableRetryStatus::Ready);
                let duplicate = match &retry_status {
                    QueuedAvailableRetryStatus::Ready => None,
                    QueuedAvailableRetryStatus::Backoff { message_id, .. }
                    | QueuedAvailableRetryStatus::Exhausted { message_id, .. } => {
                        Some(message_id.clone())
                    }
                }
                .map(scheduler::SchedulerDuplicateEvidence::QueuedAvailableMessage);
                let decision = scheduler::decide_next_action(
                    &scheduler_projection,
                    scheduler::SchedulerBoundary::IdleTick,
                    scheduler::SchedulerInput::IdleSignal(
                        scheduler::SchedulerIdleSignal::QueuedAvailable {
                            work_item: &queued,
                            work_item_generation: generation,
                            duplicate: duplicate.clone(),
                        },
                    ),
                );
                if !matches!(
                    decision.kind,
                    scheduler::SchedulerDecisionKind::EmitSystemTick
                ) {
                    self.append_scheduler_decision(&decision).await?;
                    return Ok(false);
                }
                if !self
                    .emit_system_tick_from_work_queue_with_replies(
                        &queued,
                        generation,
                        "queued_available",
                        Some(&decision),
                        waiting,
                        None,
                    )
                    .await?
                {
                    return Ok(false);
                }
                Ok(true)
            }
            Some(IdleTickTrigger::WakeHint(pending)) => {
                let duplicate = self
                    .duplicate_wake_hint_message_id(&pending)?
                    .map(scheduler::SchedulerDuplicateEvidence::WakeHintMessage);
                let decision = scheduler::decide_next_action(
                    &scheduler_projection,
                    scheduler::SchedulerBoundary::IdleTick,
                    scheduler::SchedulerInput::IdleSignal(
                        scheduler::SchedulerIdleSignal::WakeHint {
                            pending: &pending,
                            duplicate,
                        },
                    ),
                );
                if !matches!(
                    decision.kind,
                    scheduler::SchedulerDecisionKind::EmitSystemTick
                ) {
                    self.append_scheduler_decision(&decision).await?;
                    let mut guard = self.begin_mutation().await?;
                    if guard.state.pending_wake_hint.as_ref() == Some(&pending) {
                        guard.state.pending_wake_hint = None;
                        guard.persist_state(&self.inner.storage).await?;
                    }
                    drop(guard);
                    return Ok(false);
                }
                if waiting.ids.is_empty() {
                    self.append_scheduler_decision(&decision).await?;
                }
                if !self
                    .emit_system_tick_from_wake_hint_with_replies(
                        &pending,
                        decision.work_item_id.as_deref(),
                        waiting,
                    )
                    .await?
                {
                    return Ok(false);
                }
                if !waiting.ids.is_empty() {
                    self.append_scheduler_decision(&decision).await?;
                }

                #[cfg(test)]
                if crate::runtime::test_util::checkpoint_matches_agent(&self.agent_id().await?) {
                    crate::runtime::test_util::wait_at_checkpoint().await;
                }

                let mut guard = self.begin_mutation().await?;
                if guard.state.pending_wake_hint.as_ref() == Some(&pending) {
                    guard.state.pending_wake_hint = None;
                    guard.persist_state(&self.inner.storage).await?;
                }
                drop(guard);
                Ok(true)
            }
            None => {
                if let Some(decision) =
                    scheduler::wait_decision_for_projection(&scheduler_projection).map(|decision| {
                        decision.boundary(scheduler::SchedulerBoundary::IdleTick.as_str())
                    })
                {
                    self.append_scheduler_decision(&decision).await?;
                }
                Ok(false)
            }
        }
    }

    async fn append_idle_tick_audit(
        &self,
        event: AuditEvent,
        waiting: &mut scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        if waiting.ids.is_empty() {
            self.append_original_audit_event(event).await?;
        } else {
            let mut mutation = self.begin_mutation().await?;
            if !waiting.is_current(&mutation)? || waiting.has_eligible_input(&mutation) {
                return Ok(false);
            }
            mutation.append_original_audit_event(event).await?;
            // Keep the idle observation current across our own Audit publication.
            waiting.token = Some(mutation.capture_published_root()?.token);
        }
        Ok(true)
    }

    pub(super) fn next_queued_available_retry_at<'a>(
        &self,
        work_items: impl IntoIterator<Item = &'a crate::types::WorkItemRecord>,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
        let mut work_items = work_items.into_iter().peekable();
        if work_items.peek().is_none() {
            return Ok(None);
        }
        let recent_messages = self
            .inner
            .storage
            .read_recent_messages(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?;
        let mut next_retry_at: Option<chrono::DateTime<chrono::Utc>> = None;
        for work_item in work_items {
            if let Some(attempt) = Self::queued_available_retry_attempt(work_item, &recent_messages)
                .filter(|attempt| attempt.attempts < QUEUED_AVAILABLE_NO_PROGRESS_LIMIT)
            {
                next_retry_at = Some(
                    next_retry_at.map_or(attempt.retry_at, |current| current.min(attempt.retry_at)),
                );
            }
        }
        Ok(next_retry_at)
    }

    pub(super) async fn emit_due_wait_recheck(&self) -> Result<bool> {
        if self.inner.agent.lock().await.state.status == AgentStatus::Stopped {
            return Ok(false);
        }
        let now = self.now();
        let (agent_id, due) = {
            let request = super::work_reads::live_work_request();
            let mut mutation = self.begin_mutation().await?;
            if !mutation.accepts_ordinary_scheduler_preparation() {
                return Ok(false);
            }
            mutation.prepare_owner_work_request(&request).await?;
            let observation = mutation.capture_work_read(&request)?;
            let due = observation.work.due_wait_recheck(now)?.cloned();
            (observation.state.id.clone(), due)
        };
        let Some(condition) = due else {
            return Ok(false);
        };
        let recheck_at = condition
            .recheck_at()
            .expect("due wait must have a recheck deadline");
        let recheck_at_key = recheck_at.to_rfc3339();
        let wake = condition
            .continuation
            .as_ref()
            .and_then(|value| value.get("wake"))
            .cloned();
        let resource = condition
            .continuation
            .as_ref()
            .and_then(|value| value.get("resource"))
            .cloned();
        let mut message = MessageEnvelope::new(
            agent_id.clone(),
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "wait_condition_recheck".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: format!(
                    "WaitFor recheck deadline reached for wait {}.",
                    condition.id
                ),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.id = crate::ids::wait_recheck_message_id(&condition.id, &recheck_at_key);
        message.work_item_id.clone_from(&condition.work_item_id);
        message
            .source_refs
            .insert("wait_id".into(), condition.id.clone());
        message.metadata = Some(serde_json::json!({
            "wait_condition_recheck": {
                "wait_id": condition.id,
                "recheck_at": recheck_at,
                "wake": wake,
                "resource": resource,
                "waiting_for": condition.waiting_for,
            }
        }));
        self.append_original_audit_event(AuditEvent::legacy(
            "wait_condition_recheck_due",
            serde_json::json!({
                "agent_id": agent_id,
                "wait_id": message.source_refs.get("wait_id"),
                "message_id": message.id,
                "recheck_at": recheck_at,
            }),
        ))
        .await?;
        let _ = self.enqueue(message).await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "wait_condition_recheck_enqueued",
            serde_json::json!({
                "agent_id": agent_id,
                "wait_id": condition.id,
                "message_id": crate::ids::wait_recheck_message_id(
                    &condition.id,
                    &recheck_at_key,
                ),
                "recheck_at": recheck_at,
            }),
        ))
        .await?;
        Ok(true)
    }

    async fn filter_suppressed_queued_available_work_items(
        &self,
        projection: &mut scheduler::SchedulerProjection,
    ) -> Result<std::collections::HashMap<String, QueuedAvailableRetryStatus>> {
        let now = self.now();
        let recent_messages = if projection.queued_runnable_work_items.is_empty() {
            Vec::new()
        } else {
            self.inner
                .storage
                .read_recent_messages(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
        };
        let mut retry_statuses =
            std::collections::HashMap::with_capacity(projection.queued_runnable_work_items.len());
        for work_item in projection.queued_runnable_work_items.iter() {
            let status = Self::queued_available_retry_status(work_item, &now, &recent_messages);
            match &status {
                QueuedAvailableRetryStatus::Backoff {
                    attempts,
                    retry_at,
                    episode_key,
                    message_id,
                } => {
                    self.append_queued_available_retry_event(
                        "work_queue_redispatch_backoff_scheduled",
                        episode_key,
                        Some(*attempts),
                        serde_json::json!({
                            "subsystem": "work_queue",
                            "work_item_id": work_item.id,
                            "work_item_revision": work_item.revision,
                            "no_progress_attempts": attempts,
                            "retry_at": retry_at.to_rfc3339(),
                            "message_id": message_id
                        }),
                    )
                    .await?
                }
                QueuedAvailableRetryStatus::Exhausted {
                    attempts,
                    episode_key,
                    message_id,
                } => {
                    self.append_queued_available_retry_event(
                        "work_queue_redispatch_stalled",
                        episode_key,
                        None,
                        serde_json::json!({
                            "subsystem": "work_queue",
                            "work_item_id": work_item.id,
                            "work_item_revision": work_item.revision,
                            "no_progress_attempts": attempts,
                            "awaiting": "new_external_signal_or_work_item_update",
                            "message_id": message_id
                        }),
                    )
                    .await?
                }
                QueuedAvailableRetryStatus::Ready => {}
            }
            retry_statuses.insert(work_item.id.clone(), status);
        }
        projection.queued_runnable_work_items.retain(|work_item| {
            retry_statuses
                .get(&work_item.id)
                .is_some_and(|status| matches!(status, QueuedAvailableRetryStatus::Ready))
        });
        Ok(retry_statuses)
    }

    fn queued_available_retry_status(
        work_item: &crate::types::WorkItemRecord,
        now: &chrono::DateTime<chrono::Utc>,
        recent_messages: &[MessageEnvelope],
    ) -> QueuedAvailableRetryStatus {
        let Some(attempt) = Self::queued_available_retry_attempt(work_item, recent_messages) else {
            return QueuedAvailableRetryStatus::Ready;
        };
        if attempt.attempts >= QUEUED_AVAILABLE_NO_PROGRESS_LIMIT {
            return QueuedAvailableRetryStatus::Exhausted {
                message_id: attempt.message_id,
                attempts: attempt.attempts,
                episode_key: attempt.episode_key,
            };
        }
        if now < &attempt.retry_at {
            return QueuedAvailableRetryStatus::Backoff {
                message_id: attempt.message_id,
                attempts: attempt.attempts,
                retry_at: attempt.retry_at,
                episode_key: attempt.episode_key,
            };
        }
        QueuedAvailableRetryStatus::Ready
    }

    fn queued_available_retry_attempt(
        work_item: &crate::types::WorkItemRecord,
        recent_messages: &[MessageEnvelope],
    ) -> Option<QueuedAvailableRetryAttempt> {
        let latest_external_signal = recent_messages
            .iter()
            .filter(|message| is_queued_available_retry_signal(message))
            .max_by_key(|message| message.created_at);
        let episode_key = format!(
            "{}:{}:{}",
            work_item.id,
            work_item.revision,
            latest_external_signal.map_or("initial", |message| message.id.as_str())
        );
        let latest_signal_at = latest_external_signal.map(|message| message.created_at);
        let mut attempts = recent_messages
            .iter()
            .filter(|message| {
                is_runtime_work_queue_message_for_work_item(
                    message,
                    &work_item.id,
                    "queued_available",
                ) && message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("work_queue"))
                    .and_then(|metadata| metadata.get("work_item_revision"))
                    .and_then(serde_json::Value::as_u64)
                    == Some(work_item.revision)
                    && latest_signal_at.is_none_or(|signal_at| message.created_at > signal_at)
            })
            .collect::<Vec<_>>();
        attempts.sort_by_key(|message| message.created_at);
        let Some(last_tick) = attempts.last() else {
            return None;
        };
        let attempt_count = attempts.len();
        let retry_delay = match attempt_count {
            1 => chrono::Duration::minutes(1),
            2 => chrono::Duration::minutes(5),
            _ => chrono::Duration::minutes(30),
        };
        let retry_at = last_tick.created_at + retry_delay;
        Some(QueuedAvailableRetryAttempt {
            message_id: last_tick.id.clone(),
            attempts: attempt_count,
            retry_at,
            episode_key,
        })
    }

    async fn append_queued_available_retry_event(
        &self,
        kind: &str,
        episode_key: &str,
        attempt_count: Option<usize>,
        data: serde_json::Value,
    ) -> Result<()> {
        let already_recorded = self
            .inner
            .storage
            .read_recent_events(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .iter()
            .any(|event| {
                event.kind == kind
                    && event
                        .data
                        .get("episode_key")
                        .and_then(serde_json::Value::as_str)
                        == Some(episode_key)
                    && attempt_count.is_none_or(|attempt_count| {
                        event
                            .data
                            .get("no_progress_attempts")
                            .and_then(serde_json::Value::as_u64)
                            == Some(attempt_count as u64)
                    })
            });
        if already_recorded {
            return Ok(());
        }
        let mut data = data;
        data["episode_key"] = serde_json::Value::String(episode_key.to_string());
        self.append_original_audit_event(AuditEvent::legacy(kind, data))
            .await?;
        Ok(())
    }

    fn duplicate_continue_active_result_brief_id(
        &self,
        work_item: &crate::types::WorkItemRecord,
        generation: Option<u64>,
        tasks: &super::resident_task::CapturedTasks,
    ) -> Result<Option<String>> {
        if let Some((message_id, message_created_at)) = self.duplicate_work_queue_tick_message_id(
            &scheduler::work_queue_tick_idempotency_key(work_item, "continue_active", generation),
        )? {
            // Same rationale as duplicate_queued_available_message_id: a provider
            // failure during the active continuation turn must not permanently
            // suppress the retry tick when the WorkItem still has pending work.
            if self.has_work_signal_after(
                work_item,
                message_created_at,
                "continue_active",
                tasks,
            )? {
                return Ok(None);
            }
            return Ok(Some(message_id));
        }
        let recent_briefs = self
            .inner
            .storage
            .read_recent_briefs(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?;
        let Some(result_brief) =
            latest_nonempty_result_brief_for_work_item(&recent_briefs, &work_item.id)
        else {
            return Ok(None);
        };

        // A turn that explicitly unblocked or unwound this WorkItem via
        // PickWorkItem(clear_blocker=true / continuation_resolved) emits an
        // acknowledgement brief before the WorkItem's own continuation turn has
        // run. Allow the independent continue_active turn; subsequent turns
        // without blocker clearance still deduplicate normally.
        if self.result_brief_turn_unblocked_work_item(result_brief, &work_item.id)? {
            return Ok(None);
        }

        if self.has_work_signal_after(
            work_item,
            result_brief.created_at,
            "continue_active",
            tasks,
        )? {
            return Ok(None);
        }

        Ok(Some(result_brief.id.clone()))
    }

    fn result_brief_turn_unblocked_work_item(
        &self,
        result_brief: &BriefRecord,
        work_item_id: &str,
    ) -> Result<bool> {
        let Some(turn_id) = result_brief.turn_id.as_deref() else {
            return Ok(false);
        };
        Ok(self
            .inner
            .storage
            .read_recent_tool_executions(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .iter()
            .any(|tool| is_blocker_clearing_pick_for_turn(tool, turn_id, work_item_id)))
    }

    fn duplicate_work_queue_tick_message_id(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<(String, chrono::DateTime<chrono::Utc>)>> {
        Ok(self
            .inner
            .storage
            .read_recent_messages(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .into_iter()
            .rev()
            .filter(|message| {
                matches!(
                    (&message.kind, &message.origin),
                    (MessageKind::SystemTick, MessageOrigin::System { subsystem })
                        if subsystem == "work_queue"
                )
            })
            .find(|message| {
                message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("work_queue"))
                    .and_then(|metadata| metadata.get("idempotency_key"))
                    .and_then(|value| value.as_str())
                    == Some(idempotency_key)
            })
            .map(|message| (message.id, message.created_at)))
    }

    fn duplicate_wake_hint_message_id(&self, pending: &PendingWakeHint) -> Result<Option<String>> {
        let idempotency_key = scheduler::wake_hint_idempotency_key(pending);
        Ok(self
            .inner
            .storage
            .read_recent_messages(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .into_iter()
            .rev()
            .filter(|message| {
                matches!(
                    (&message.kind, &message.origin),
                    (MessageKind::SystemTick, MessageOrigin::System { subsystem })
                        if subsystem == "wake_hint"
                )
            })
            .find(|message| {
                message
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("wake_hint"))
                    .and_then(|metadata| metadata.get("idempotency_key"))
                    .and_then(|value| value.as_str())
                    == Some(idempotency_key.as_str())
            })
            .map(|message| message.id))
    }

    pub async fn emit_system_tick_from_wake_hint_with_decision(
        &self,
        pending: &PendingWakeHint,
    ) -> Result<bool> {
        let mut mutation = self.begin_mutation().await?;
        if !mutation.accepts_ordinary_scheduler_preparation() {
            return Ok(false);
        }
        let read = mutation
            .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
            .await?;
        drop(mutation);
        let projection = &read.projection;
        let duplicate = self
            .duplicate_wake_hint_message_id(pending)?
            .map(scheduler::SchedulerDuplicateEvidence::WakeHintMessage);
        let decision = scheduler::decide_next_action(
            projection,
            scheduler::SchedulerBoundary::IdleTick,
            scheduler::SchedulerInput::IdleSignal(scheduler::SchedulerIdleSignal::WakeHint {
                pending,
                duplicate,
            }),
        );
        self.append_scheduler_decision(&decision).await?;
        if !matches!(
            decision.kind,
            scheduler::SchedulerDecisionKind::EmitSystemTick
        ) {
            return Ok(false);
        }
        self.emit_system_tick_from_wake_hint(pending, decision.work_item_id.as_deref())
            .await?;
        Ok(true)
    }

    fn has_work_signal_after(
        &self,
        work_item: &crate::types::WorkItemRecord,
        anchor: chrono::DateTime<chrono::Utc>,
        ignored_runtime_reason: &str,
        tasks: &super::resident_task::CapturedTasks,
    ) -> Result<bool> {
        let work_item_id = work_item.id.as_str();
        let mut recent_events: Option<Vec<AuditEvent>> = None;

        if work_item.updated_at > anchor {
            let events = self
                .inner
                .storage
                .read_recent_events(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?;
            if self.work_item_updated_signal_after(work_item, anchor, &events)? {
                return Ok(true);
            }
            recent_events = Some(events);
        }

        if self
            .inner
            .storage
            .read_recent_messages(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .iter()
            .any(|message| {
                message.created_at > anchor
                    && !is_runtime_work_queue_message_for_work_item(
                        message,
                        work_item_id,
                        ignored_runtime_reason,
                    )
            })
        {
            return Ok(true);
        }

        if self
            .inner
            .storage
            .read_recent_tool_executions(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?
            .iter()
            .any(|tool| {
                tool.created_at > anchor
                    && tool
                        .work_item_id
                        .as_deref()
                        .is_none_or(|id| id == work_item_id)
            })
        {
            return Ok(true);
        }

        if super::task_reads::active_task_updated_after(tasks, anchor)? {
            return Ok(true);
        }

        let recent_events = match recent_events {
            Some(events) => events,
            None => self
                .inner
                .storage
                .read_recent_events(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT)?,
        };
        if recent_events
            .iter()
            .any(|event| event.kind == "runtime_error" && event.created_at > anchor)
        {
            return Ok(true);
        }

        Ok(false)
    }

    fn work_item_updated_signal_after(
        &self,
        work_item: &crate::types::WorkItemRecord,
        anchor: chrono::DateTime<chrono::Utc>,
        recent_events: &[AuditEvent],
    ) -> Result<bool> {
        if work_item.updated_at <= anchor {
            return Ok(false);
        }

        let work_item_id = work_item.id.as_str();
        if recent_events
            .iter()
            .any(|event| is_work_item_written_after(event, work_item_id, anchor))
        {
            return Ok(true);
        }

        if recent_events.iter().any(|event| {
            is_work_item_refs_updated_for_revision(event, work_item_id, work_item.revision)
        }) {
            return Ok(false);
        }

        // If the bounded recent-events scan is saturated, inspect persisted
        // WorkItem audit events so an older post-brief refs refresh cannot age
        // out of the window and re-arm continue_active.
        if recent_events.len() >= CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT {
            return self.work_item_updated_signal_after_from_db(work_item, anchor);
        }

        Ok(true)
    }

    fn work_item_updated_signal_after_from_db(
        &self,
        work_item: &crate::types::WorkItemRecord,
        anchor: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool> {
        let work_item_id = work_item.id.as_str();
        let revision = work_item.revision;
        let agent_id = work_item.agent_id.as_str();
        self.inner.runtime_db.with_read(|connection| {
            let mut statement = connection.prepare(
                "SELECT data_json FROM audit_events
                 WHERE agent_id = ?1
                   AND kind IN ('work_item_written', 'work_item_refs_updated')
                 ORDER BY event_seq DESC, created_at DESC",
            )?;
            let mut rows = statement.query(rusqlite::params![agent_id])?;
            let mut revision_is_refs_only = false;
            while let Some(row) = rows.next()? {
                let raw: String = row.get(0)?;
                let event: AuditEvent = serde_json::from_str(&raw)?;
                if is_work_item_written_after(&event, work_item_id, anchor) {
                    return Ok(true);
                }
                if is_work_item_refs_updated_for_revision(&event, work_item_id, revision) {
                    revision_is_refs_only = true;
                }
            }
            Ok(!revision_is_refs_only)
        })
    }

    pub(super) async fn emit_system_tick_from_wake_hint(
        &self,
        pending: &PendingWakeHint,
        work_item_id_override: Option<&str>,
    ) -> Result<()> {
        self.emit_system_tick_from_wake_hint_with_replies(
            pending,
            work_item_id_override,
            &scheduler_executor::WaitingReplyQueue::default(),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn emit_system_tick_from_wake_hint_with_replies(
        &self,
        pending: &PendingWakeHint,
        work_item_id_override: Option<&str>,
        waiting: &scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        let correlation_id = pending.correlation_id.clone();
        let causation_id = pending.causation_id.clone();
        let work_item_id = match work_item_id_override {
            Some(id) => Some(id.to_string()),
            None => {
                self.wake_hint_work_item_id(pending.external_trigger_id.as_deref())
                    .await?
            }
        };
        let idempotency_key = match waiting.inbox.as_deref() {
            Some(admission) => {
                let batch = &admission.batch;
                format!("inbox:{}:{}:{}", batch.instance, batch.after, batch.through)
            }
            None => scheduler::wake_hint_idempotency_key(pending),
        };
        let mut message = MessageEnvelope::new(
            self.agent_id().await?,
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "wake_hint".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: format!("wake hint: {}", pending.reason),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.metadata = Some(serde_json::json!({
            "wake_hint": {
                "idempotency_key": idempotency_key,
                "reason": pending.reason,
                "description": pending.description,
                "source": pending.source,
                "scope": pending.scope,
                "external_trigger_id": pending.external_trigger_id,
                "work_item_id": work_item_id,
                "resource": pending.resource,
                "body": pending.body,
                "content_type": pending.content_type,
                "correlation_id": correlation_id,
                "causation_id": causation_id,
                "created_at": pending.created_at
            }
        }));
        message.work_item_id = work_item_id;
        message.correlation_id = correlation_id;
        message.causation_id = causation_id;
        if let Some(wait_id) = self
            .exact_external_wait_correlation(pending.external_trigger_id.as_deref())
            .await?
        {
            message.source_refs.insert("wait_id".into(), wait_id);
        }
        if waiting.inbox.is_some() {
            return self.enqueue_idle_tick_with_replies(message, waiting).await;
        }
        let event = AuditEvent::legacy(
            "system_tick_emitted",
            serde_json::json!({
                "subsystem": "wake_hint",
                "wake_hint": message
                    .metadata
                    .as_ref()
                    .and_then(|value| value.get("wake_hint"))
                    .cloned()
            }),
        );
        self.emit_idle_tick(message, event, waiting).await
    }

    pub(super) async fn emit_system_tick_from_work_queue(
        &self,
        work_item: &crate::types::WorkItemRecord,
        work_item_generation: Option<u64>,
        reason: &str,
        decision: Option<&scheduler::SchedulerDecision>,
    ) -> Result<()> {
        self.emit_system_tick_from_work_queue_with_replies(
            work_item,
            work_item_generation,
            reason,
            decision,
            &mut scheduler_executor::WaitingReplyQueue::default(),
            None,
        )
        .await?;
        Ok(())
    }

    async fn emit_system_tick_from_work_queue_with_replies(
        &self,
        work_item: &crate::types::WorkItemRecord,
        work_item_generation: Option<u64>,
        reason: &str,
        decision: Option<&scheduler::SchedulerDecision>,
        waiting: &mut scheduler_executor::WaitingReplyQueue,
        failure_key: Option<&str>,
    ) -> Result<bool> {
        let idempotency_key =
            scheduler::work_queue_tick_idempotency_key(work_item, reason, work_item_generation);
        let mut message = MessageEnvelope::new(
            self.agent_id().await?,
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "work_queue".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: if failure_key.is_some() {
                    "A previous wake failed. Check durable progress and external results before continuing. Do not repeat external actions or infer new authorization from this wake.".into()
                } else if reason == "queued_available" {
                    format!("Queued work item is available: {}", work_item.objective)
                } else {
                    format!("Continue current work item: {}", work_item.objective)
                },
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.metadata = Some(serde_json::json!({
            "work_queue": {
                "reason": reason,
                "idempotency_key": idempotency_key,
                "work_item_id": work_item.id,
                "work_item_revision": work_item.revision,
                "work_item_generation": work_item_generation,
                "objective": work_item.objective,
                "state": work_item.state,
                "runtime_switched_current_item": false
            }
        }));
        message.work_item_id = Some(work_item.id.clone());
        if let Some(key) = failure_key {
            message.id = format!("msg:{key}");
            message
                .source_refs
                .insert("recovery_key".into(), key.into());
        }
        message.normalize_admission_fields();
        message.turn_id = normalized_turn_id(message.turn_id.as_deref());
        if message.turn_id.is_none() {
            message.turn_id = Some(crate::ids::turn_id());
        }
        let work_queue_metadata = message
            .metadata
            .as_ref()
            .and_then(|value| value.get("work_queue"))
            .cloned();
        let mut audit_events = decision
            .map(scheduler::scheduler_decision_event)
            .into_iter()
            .collect::<Vec<_>>();
        audit_events.extend([
            AuditEvent::legacy(
                "system_tick_emitted",
                serde_json::json!({
                    "subsystem": "work_queue",
                    "work_queue": work_queue_metadata
                }),
            ),
            AuditEvent::legacy(
                "message_admitted",
                serde_json::json!({
                    "message_id": message.id.clone(),
                    "agent_id": message.agent_id.clone(),
                    "kind": message.kind.clone(),
                    "origin": message.origin.clone(),
                    "authority_class": message.authority_class,
                    "delivery_surface": message.delivery_surface,
                    "admission_context": message.admission_context,
                    "trigger_kind": message.trigger_kind,
                    "work_item_id": message.work_item_id.clone(),
                    "task_id": message.task_id.clone(),
                    "source_refs": message.source_refs.clone(),
                    "correlation_id": message.correlation_id.clone(),
                    "causation_id": message.causation_id.clone(),
                }),
            ),
            AuditEvent::typed(
                RuntimeEventKind::MessageEnqueued,
                &MessageLifecycleAuditEvent::from_message(&message),
            )?,
        ]);
        let base_audit_events = audit_events.clone();
        let mut commit = {
            let agent_id = message.agent_id.clone();
            let mut attempt = 0;
            loop {
                if attempt >= super::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
                    return Err(anyhow!(
                        "work queue tick admission OCC retry exhausted for agent {}",
                        agent_id
                    ));
                }
                let mut guard = self.begin_mutation().await?;
                if let Some(key) = failure_key {
                    if !guard.accepts_ordinary_scheduler_preparation()
                        || !waiting.is_current(&guard)?
                        || waiting.has_eligible_input(&guard)
                        || guard.state.current_run_id.is_some()
                    {
                        return Ok(false);
                    }
                    let mut current = guard
                        .prepare_scheduler_read(
                            None,
                            Default::default(),
                            Default::default(),
                            self.now(),
                        )
                        .await?;
                    if !waiting.ids.is_empty() {
                        current.projection.queue_len = 0;
                        waiting.token = Some(guard.capture_published_root()?.token);
                    }
                    if !pending_wait_failure(self, &current)?.is_some_and(
                        |(work, generation, current_key)| {
                            work.id == work_item.id
                                && work.revision == work_item.revision
                                && Some(generation) == work_item_generation
                                && current_key == key
                        },
                    ) {
                        return Ok(false);
                    }
                }
                if guard.state.projection_recovery_pause.is_some()
                    && !super::workspace_recovery::is_new_agent_home_work(&guard.state, work_item)
                {
                    return Ok(false);
                }
                if !waiting.ids.is_empty()
                    && (!waiting.is_current(&guard)? || waiting.has_eligible_input(&guard))
                {
                    return Ok(false);
                }
                let expected_persisted_state = guard.committed_state().clone();
                let mut committed_state = guard.state.clone();
                let previous_status = committed_state.status.clone();
                let previous_sleeping_until = committed_state.sleeping_until;
                committed_state.pending = guard.queue.len().saturating_add(1);
                committed_state.last_wake_reason = Some(format!("{:?}", message.kind));
                let mut audit_events = base_audit_events.clone();
                if scheduler::apply_message_wake_projection(&mut committed_state) {
                    audit_events.push(AuditEvent::legacy(
                        "scheduler_posture_decision",
                        serde_json::json!({
                            "boundary": "message_admission",
                            "reason": "message_admission_wake",
                            "previous_status": previous_status,
                            "next_status": committed_state.status,
                            "evidence": [
                                format!("message_id={}", message.id),
                                format!("message_kind={:?}", message.kind),
                                format!("previous_sleeping_until={previous_sleeping_until:?}"),
                            ],
                        }),
                    ));
                }
                let queue_record = QueueEntryRecord {
                    message_id: message.id.clone(),
                    agent_id: message.agent_id.clone(),
                    priority: message.priority.clone(),
                    status: QueueEntryStatus::Queued,
                    created_at: message.created_at,
                    updated_at: Utc::now(),
                };
                let command = crate::runtime_db::transitions::QueueTransitionCommand {
                    agent_id: message.agent_id.clone(),
                    operation: crate::runtime_db::transitions::QueueOperation::Admit,
                    mutation: crate::runtime_db::transitions::QueueMutation::Upsert(queue_record),
                    scheduler_claim_work_item: None,
                    agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                        expected: Some(Box::new(expected_persisted_state)),
                        record: Box::new(committed_state.clone()),
                    }),
                    message_evidence: vec![message.clone()],
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events,
                    notify_scheduler: true,
                    fault: self.take_transition_fault(),
                    brief_evidence: Vec::new(),
                };
                let operation_id = command.audit_events[0].id.clone();
                let commit_result = guard
                    .commit_prepared_queue(
                        operation_id,
                        crate::runtime_db::transitions::PreparedQueueTransition::new(Clone::clone(
                            &command,
                        )),
                    )
                    .await;
                let commit = match commit_result {
                    Ok(commit) => commit,
                    Err(error) => {
                        let can_retry = attempt + 1 < super::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS
                            && super::retryable_enqueue_conflict(&error, &agent_id);
                        if !can_retry {
                            return Err(error);
                        }
                        drop(guard);
                        if !self.refresh_enqueue_agent_state_baseline(&agent_id).await? {
                            return Err(error);
                        }
                        attempt += 1;
                        continue;
                    }
                };
                if !commit.applied {
                    return Err(anyhow!(
                        "work queue tick admission made no durable progress"
                    ));
                }
                break commit;
            }
        };
        commit.effects.notify_scheduler = true;
        self.apply_transition_commit(commit).await;
        Ok(true)
    }

    async fn emit_idle_tick(
        &self,
        message: MessageEnvelope,
        event: AuditEvent,
        waiting: &scheduler_executor::WaitingReplyQueue,
    ) -> Result<bool> {
        if waiting.ids.is_empty() {
            self.append_original_audit_event(event).await?;
            self.enqueue(message).await?;
        } else if self
            .enqueue_idle_tick_with_replies(message, waiting)
            .await?
        {
            self.append_original_audit_event(event).await?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}

fn pending_wait_failure(
    runtime: &RuntimeHandle,
    read: &super::state_mutation::PreparedSchedulerRead,
) -> Result<Option<(crate::types::WorkItemRecord, u64, String)>> {
    use crate::domain::execution_protocol::WorkItemExecutionState;
    if read.projection.has_blocking_active_tasks
        || read.projection.active_agent_waiting_intents != 0
        || read.projection.pending_wake_hint
        || read.projection.queue_len != 0
    {
        return Ok(None);
    }
    let Some(state) = read.inputs.execution_state_if_initialized()? else {
        return Ok(None);
    };
    // Context waits may be filtered by recent Turn ownership. A scheduler
    // recovery wake must defer to every unresolved wait of this owner.
    let unresolved = read.work.unresolved_wait_conditions()?;
    let candidates = read
        .projection
        .current_work_item
        .iter()
        .chain(read.projection.queued_runnable_work_items.iter())
        .filter_map(|work| {
            let record = state.work_items.get(&work.id)?;
            let WorkItemExecutionState::Runnable {
                generation,
                recovery_ref: Some(key),
            } = &record.state
            else {
                return None;
            };
            if !work.is_runnable()
                || work.revision != record.source_revision
                || !key.starts_with("resolved_wait_failure:")
                || unresolved
                    .iter()
                    .any(|w| w.work_item_id.as_ref() == Some(&work.id))
            {
                return None;
            }
            Some((work, *generation, key))
        });
    // Admission may reject a queued tick after an owner edit. The persisted
    // message still consumes its key; skip it before selecting an idle action.
    for (work, generation, key) in candidates {
        if runtime
            .inner
            .storage
            .read_message_by_id(&format!("msg:{key}"))?
            .is_none()
        {
            return Ok(Some((work.clone(), generation, key.clone())));
        }
    }
    Ok(None)
}

fn is_queued_available_retry_signal(message: &MessageEnvelope) -> bool {
    matches!(
        (&message.kind, &message.origin),
        (MessageKind::OperatorPrompt, MessageOrigin::Operator { .. })
            | (MessageKind::ChannelEvent, MessageOrigin::Channel { .. })
            | (MessageKind::WebhookEvent, MessageOrigin::Webhook { .. })
            | (MessageKind::CallbackEvent, MessageOrigin::Callback { .. })
            | (MessageKind::TimerTick, MessageOrigin::Timer { .. })
            | (MessageKind::TaskResult, MessageOrigin::Task { .. })
    )
}

fn latest_nonempty_result_brief_for_work_item<'a>(
    briefs: &'a [BriefRecord],
    work_item_id: &str,
) -> Option<&'a BriefRecord> {
    briefs
        .iter()
        .filter(|brief| {
            brief.kind == BriefKind::Result
                && brief.work_item_id.as_deref() == Some(work_item_id)
                && !brief.text.trim().is_empty()
        })
        .max_by_key(|brief| brief.created_at)
}

fn is_blocker_clearing_pick_for_turn(
    tool: &crate::types::ToolExecutionRecord,
    turn_id: &str,
    work_item_id: &str,
) -> bool {
    if tool.tool_name != crate::tool::names::PICK_WORK_ITEM
        || tool.status != crate::types::ToolExecutionStatus::Success
        || tool.turn_id.as_deref() != Some(turn_id)
    {
        return false;
    }
    let result = tool
        .output
        .get("envelope")
        .and_then(|envelope| envelope.get("result"));
    let target_work_item_id = result
        .and_then(|value| value.get("current_work_item_id"))
        .and_then(serde_json::Value::as_str)
        .or(tool.work_item_id.as_deref());
    if target_work_item_id != Some(work_item_id) {
        return false;
    }
    result
        .and_then(|value| value.get("transition"))
        .and_then(|value| value.get("blocker_cleared"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        || result
            .and_then(|value| value.get("continuation_resolved"))
            .is_some_and(|value| !value.is_null())
}

fn is_work_item_written_after(
    event: &AuditEvent,
    work_item_id: &str,
    anchor: chrono::DateTime<chrono::Utc>,
) -> bool {
    event.created_at > anchor
        && event.kind == "work_item_written"
        && event
            .data
            .get("work_item_id")
            .and_then(serde_json::Value::as_str)
            == Some(work_item_id)
}

fn is_work_item_refs_updated_for_revision(
    event: &AuditEvent,
    work_item_id: &str,
    revision: u64,
) -> bool {
    event.kind == "work_item_refs_updated"
        && event
            .data
            .get("work_item_id")
            .and_then(serde_json::Value::as_str)
            == Some(work_item_id)
        && event
            .data
            .get("revision")
            .and_then(serde_json::Value::as_u64)
            == Some(revision)
}

fn is_runtime_work_queue_message_for_work_item(
    message: &MessageEnvelope,
    work_item_id: &str,
    reason: &str,
) -> bool {
    matches!(
        (&message.kind, &message.origin),
        (MessageKind::SystemTick, MessageOrigin::System { subsystem }) if subsystem == "work_queue"
    ) && message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("work_queue"))
        .is_some_and(|metadata| {
            metadata.get("reason").and_then(|value| value.as_str()) == Some(reason)
                && metadata
                    .get("work_item_id")
                    .and_then(|value| value.as_str())
                    == Some(work_item_id)
        })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
