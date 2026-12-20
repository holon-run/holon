use super::*;
use std::path::{Path, PathBuf};

use super::resident_work::StateWorkQueue;
use crate::diagnostics::attribution;
use crate::runtime::closure::{derive_closure_decision, ClosureFacts};
use crate::runtime_error::RuntimeError;
#[cfg(test)]
use crate::storage::AppStorage;
use crate::types::{
    AgentLifecycleHint, AgentListEntry, AgentModelState, AgentPostureProjection,
    AgentTokenUsageSummary, BriefKind, ChildAgentBlockedReason, ChildAgentObservabilitySnapshot,
    ChildAgentPhase, CompletionReportState, ExecutionRootEntry, TaskRecord, TaskStatus, TokenUsage,
    WaitingReason, WorkItemRecord, WorkItemState, WorkspaceOccupancyRecord,
    WorkspaceProjectionMetadata, WorktreeSession,
};

pub struct LightweightAgentStateProjection {
    pub identity: AgentIdentityView,
    pub agent: AgentState,
    pub scheduling_posture: AgentPostureProjection,
    pub active_task_count: usize,
    pub lifecycle: AgentLifecycleHint,
    pub model: AgentModelState,
    pub closure: ClosureDecision,
    pub work_queue: StateWorkQueue,
}

pub(crate) struct ChildAgentSummaryObservation {
    pub(crate) state: Arc<AgentState>,
    pub(crate) active_task_count: usize,
    pub(crate) observability: ChildAgentObservabilitySnapshot,
}

fn resolve_enter_cwd(execution_root: &Path, cwd: Option<&Path>) -> Result<PathBuf> {
    let selected_cwd = match cwd {
        Some(path) if path.is_absolute() => path.to_path_buf(),
        Some(path) => execution_root.join(path),
        None => execution_root.to_path_buf(),
    };
    let normalized_root = crate::system::workspace::normalize_path(execution_root)?;
    let normalized_cwd = crate::system::workspace::normalize_path(&selected_cwd)?;
    if !normalized_cwd.starts_with(&normalized_root) {
        return Err(anyhow!(
            "cwd {} escapes execution root {}",
            selected_cwd.display(),
            execution_root.display()
        ));
    }
    Ok(selected_cwd)
}

pub(crate) struct ExistingGitWorktreeWorkspace {
    pub(crate) workspace: WorkspaceEntry,
    pub(crate) worktree_root: PathBuf,
    pub(crate) suggested_isolation_label: Option<String>,
}

impl RuntimeHandle {
    pub(super) async fn maybe_commit_turn_end_work_item_transition(
        &self,
    ) -> Result<Option<crate::types::WorkItemRecord>> {
        let (turn_index, work_item_id) = {
            let mut guard = self.begin_mutation().await?;
            let turn_index = guard.state.turn_index;
            let turn_completed = guard
                .state
                .last_turn_terminal
                .as_ref()
                .is_some_and(|record| record.turn_index == turn_index);
            if !turn_completed {
                return Ok(None);
            }
            let work_item_id = guard.state.current_turn_work_item_id.take();
            guard.persist_state(&self.inner.storage).await?;
            (turn_index, work_item_id)
        };

        let current_turn_id = {
            let guard = self.inner.agent.lock().await;
            guard.state.current_turn_id.clone()
        };
        if let Some(turn_id) = current_turn_id.as_deref() {
            self.mark_pending_completion_reports_missing(turn_id)
                .await?;
        }

        let Some(work_item_id) = work_item_id else {
            return Ok(None);
        };

        let mut mutation = self.begin_mutation().await?;
        let read = mutation
            .prepare_scheduler_read(
                None,
                std::collections::BTreeSet::from([
                    super::resident_input_evidence::InputEvidenceKey::new(
                        super::resident_input_evidence::InputEvidenceFamily::WorkExecution,
                        &work_item_id,
                    ),
                ]),
                Default::default(),
                self.now(),
            )
            .await?;
        drop(mutation);
        let closure = Self::closure_decision_from_projection(&read.state, &read.projection, None)?;
        let Some(latest) = read.work.work_item(&work_item_id)?.cloned() else {
            self.append_original_audit_event(AuditEvent::legacy(
                "work_item_turn_end_commit_skipped",
                serde_json::json!({
                    "agent_id": self.agent_id().await?,
                    "turn_index": turn_index,
                    "work_item_id": work_item_id,
                    "reason": "missing_bound_work_item",
                    "closure": closure,
                }),
            ))
            .await?;
            return Ok(None);
        };

        let mut refreshed = latest.clone();
        let plan_artifact_changed = crate::work_item_plan::refresh_plan_artifact_metadata(
            self.agent_home().as_path(),
            &mut refreshed,
        )?;
        // `blocked_by` is a display field owned by explicit agent writes. Turn-end
        // neither derives it from the closure decision nor clears it.
        let wrote_new_snapshot = plan_artifact_changed;
        let committed = if wrote_new_snapshot {
            let record = crate::types::WorkItemRecord {
                revision: latest.revision + 1,
                blocked_by: latest.blocked_by.clone(),
                blocked_by_wait_id: latest.blocked_by_wait_id.clone(),
                updated_at: chrono::Utc::now(),
                turn_id: current_turn_id,
                ..refreshed
            };
            let mut audit_events = Vec::new();
            if plan_artifact_changed {
                if let Some(event) = self.work_item_plan_artifact_refreshed_event(&record) {
                    audit_events.push(event);
                }
            }
            audit_events.push(self.work_item_written_event(
                "turn_end_committed",
                &record,
                Value::Null,
            ));
            let agent_id = self.agent_id().await?;
            let mut mutation = self.begin_mutation().await?;
            let command = crate::runtime_db::transitions::WorkItemTransitionCommand {
                agent_id,
                mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                    record: record.clone(),
                    expected_revision: latest.revision,
                },
                agent_state: None,
                brief_evidence: Vec::new(),
                audit_events,
                index_changes: self.inner.storage.index_changes_for_work_item(&record)?,
                notify_scheduler: true,
                fault: self.take_transition_fault(),
            };
            let operation_id = command.audit_events[0].id.clone();
            let commit = mutation
                .commit_work_transition(
                    operation_id,
                    command,
                    crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
                    true,
                )
                .await?;
            drop(mutation);
            self.apply_transition_commit(commit).await;
            record
        } else {
            latest
        };

        self.append_original_audit_event(AuditEvent::legacy(
            "work_item_turn_end_committed",
            serde_json::json!({
                "agent_id": self.agent_id().await?,
                "turn_index": turn_index,
                "work_item_id": committed.id,
                "committed_state": committed.state,
                "wrote_new_snapshot": wrote_new_snapshot,
                "plan_artifact_changed": plan_artifact_changed,
                "closure": closure,
            }),
        ))
        .await?;
        Ok(Some(committed))
    }

    async fn mark_pending_completion_reports_missing(&self, turn_id: &str) -> Result<()> {
        let request = super::work_reads::live_work_request();
        let mut mutation = self.begin_mutation().await?;
        mutation.prepare_owner_work_request(&request).await?;
        let read = mutation.capture_work_read(&request)?;
        drop(mutation);
        // The completion contract permits Pending only on Completing Work;
        // complete live coverage includes every such owner, without history scans.
        let candidate_refs = read
            .work
            .live_work_items()?
            .into_iter()
            .filter(|work_item| {
                work_item.result_brief_id.is_none()
                    && work_item.completion_intent.as_ref().is_some_and(|intent| {
                        intent.report_state == CompletionReportState::Pending
                            && intent.source_turn_id.as_deref() == Some(turn_id)
                    })
            })
            .collect::<Vec<_>>();
        let candidates = candidate_refs.into_iter().cloned().collect::<Vec<_>>();
        for existing in candidates {
            let mut completion_intent = existing
                .completion_intent
                .clone()
                .ok_or_else(|| anyhow!("missing completion intent disappeared"))?;
            completion_intent.report_state = CompletionReportState::Missing;
            completion_intent.updated_at = Utc::now();
            let record = WorkItemRecord {
                revision: existing.revision + 1,
                completion_intent: Some(completion_intent),
                updated_at: Utc::now(),
                ..existing
            };
            let mut mutation = self.begin_mutation().await?;
            let command = crate::runtime_db::transitions::WorkItemTransitionCommand {
                agent_id: record.agent_id.clone(),
                mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                    record: record.clone(),
                    expected_revision: record.revision - 1,
                },
                agent_state: None,
                brief_evidence: Vec::new(),
                audit_events: vec![AuditEvent::legacy(
                    "work_item_completion_report_missing",
                    serde_json::json!({
                        "agent_id": record.agent_id.clone(),
                        "work_item_id": record.id.clone(),
                        "turn_id": turn_id,
                    }),
                )],
                index_changes: self.inner.storage.index_changes_for_work_item(&record)?,
                notify_scheduler: false,
                fault: self.take_transition_fault(),
            };
            let operation_id = command.audit_events[0].id.clone();
            let commit = mutation
                .commit_work_transition(
                    operation_id,
                    command,
                    crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
                    true,
                )
                .await?;
            drop(mutation);
            self.apply_transition_commit(commit).await;
        }
        Ok(())
    }

    pub(crate) fn closure_decision_from_projection(
        state: &AgentState,
        projection: &scheduler::SchedulerProjection,
        runtime_error_override: Option<bool>,
    ) -> Result<ClosureDecision> {
        Self::derive_closure_from_projection(state, projection, runtime_error_override)
    }

    /// Native finalization already prepaid the complete projection/planner chain.
    pub(crate) fn closure_decision_from_final_work(
        state: &AgentState,
        projection: &scheduler::SchedulerProjection,
        admitted: &crate::runtime_db::dispatch_memory::AdmittedFinalWork<'_, '_>,
    ) -> Result<ClosureDecision> {
        admitted.validate_closure_scope(&state.id)?;
        Self::derive_closure_from_projection(state, projection, None)
    }

    fn derive_closure_from_projection(
        state: &AgentState,
        projection: &scheduler::SchedulerProjection,
        runtime_error_override: Option<bool>,
    ) -> Result<ClosureDecision> {
        let runtime_error = runtime_error_override.unwrap_or(projection.runtime_error);
        derive_closure_decision(ClosureFacts {
            runtime_error,
            awaiting_operator_input: projection.current_work_item_waits_for_operator(),
            active_blocking_tasks: projection
                .active_tasks
                .iter()
                .filter(|task| task.is_blocking())
                .count(),
            active_waiting_intents: projection.active_waiting_intents,
            active_agent_waiting_intents: projection.active_agent_waiting_intents,
            active_timers: projection.active_timers,
            waiting_work_item_scheduling_state: projection.waiting_work_item_scheduling_state,
            work_signal: projection.try_work_reactivation_signal()?,
            turn_started: state.turn_index > 0,
            turn_in_progress: state.current_run_id.is_some(),
            turn_terminal_kind: state
                .last_turn_terminal
                .as_ref()
                .filter(|record| record.turn_index == state.turn_index)
                .map(|record| record.kind),
            runtime_posture: Some(if state.status == AgentStatus::Asleep {
                RuntimePosture::Sleeping
            } else {
                RuntimePosture::Awake
            }),
        })
    }

    pub(super) async fn append_state_changed_events(&self, state: &AgentState) -> Result<()> {
        let state_payload = AgentStateChangedEvent::from_state(state);
        self.append_original_audit_event(AuditEvent::typed(
            RuntimeEventKind::AgentStateChanged,
            &state_payload,
        )?)
        .await
    }

    pub async fn control(&self, action: ControlAction) -> Result<()> {
        let admission = self.execution_admission_lease()?;
        self.control_admitted(action, admission).await
    }

    /// Trusted in-process callers freeze one new intent. Host/direct transport
    /// callers freeze earlier, before any unload/activation handoff.
    pub(crate) async fn control_admitted(
        &self,
        action: ControlAction,
        admission: super::execution_admission::ExecutionLease,
    ) -> Result<()> {
        let (key, invocation) =
            self.freeze_direct_control(action, AuthorityClass::RuntimeInstruction);
        self.control_command_admitted(key, invocation, admission)
            .await
    }

    pub(crate) async fn control_command_admitted(
        &self,
        key: crate::runtime_db::control_transition::ControlKey,
        invocation: crate::runtime_db::control_transition::ControlInvocation,
        admission: super::execution_admission::ExecutionLease,
    ) -> Result<()> {
        let (send, receive) = tokio::sync::oneshot::channel();
        let runtime = self.clone();
        self.spawn_owned_mutation(async move {
            // Accepted responsibility survives cancellation of the API receiver.
            let _admission = admission;
            let result = runtime.apply_frozen_control_command(key, invocation).await;
            let _ = send.send(result);
        })?;
        receive
            .await
            .map_err(|_| anyhow!("owned Control worker ended without an outcome"))?
    }

    pub(super) async fn apply_frozen_control_command(
        &self,
        key: crate::runtime_db::control_transition::ControlKey,
        invocation: crate::runtime_db::control_transition::ControlInvocation,
    ) -> Result<()> {
        // Historical original outcome lookup precedes current identity/posture
        // OCC; this lookup cannot provide any historical installation delta.
        if let Some(receipt) = self
            .inner
            .runtime_db
            .control_receipt(&key, &invocation, None)?
        {
            self.resume_original_control_cancellation(&receipt).await?;
            return Ok(());
        }
        let mut mutation = match self.begin_mutation().await {
            Ok(mutation) => mutation,
            Err(error) => {
                if invocation.action.canonical() == ControlAction::Stop
                    && self
                        .validate_mutation_identity()
                        .is_err_and(|identity_error| {
                            identity_error
                                .downcast_ref::<state_mutation::RuntimeMutationIdentityRetired>()
                                .is_some()
                        })
                {
                    self.retire_instance_locally("agent_identity_retired").await;
                }
                return Err(error);
            }
        };
        // Another instance of this same original operation may have committed
        // while we waited for its owner reservation.
        if let Some(receipt) = self
            .inner
            .runtime_db
            .control_receipt(&key, &invocation, None)?
        {
            drop(mutation);
            self.resume_original_control_cancellation(&receipt).await?;
            return Ok(());
        }
        let prepared = self
            .prepare_runtime_control(&mutation, key, invocation)
            .await?;
        let receipt = mutation.commit_control(&prepared).await?;
        drop(mutation);
        tracing::debug!(agent_id = %receipt.key.agent_id, command_id = %receipt.key.command_id,
            action = ?receipt.outcome.action, changed = receipt.outcome.changed,
            "atomic Control original outcome published");
        self.inner.notify.notify_one();
        Ok(())
    }

    /// An unsuccessful admission leaves the runtime available.
    pub(crate) async fn admit_idle_cleanup<T>(
        &self,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let _mutation = self.begin_mutation().await?;
        self.admit_idle_cleanup_reserved(admit).await
    }

    /// Pure read-only in-memory idle check matching [`Self::admit_idle_cleanup_reserved`].
    /// Never quiesces refresh, closes admission, mutates shutdown state, or wakes the runtime.
    pub(crate) async fn peek_idle_cleanup_blocker(&self) -> Option<&'static str> {
        if self
            .inner
            .shutdown_requested
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some("runtime_exiting");
        }
        if self.resource_refresh_busy_for_cleanup() {
            return Some("resource_refresh_exit_pending");
        }
        let guard = self.inner.agent.lock().await;
        let tasks = self.inner.task_handles.lock().await;
        if !(matches!(
            guard.state.status,
            AgentStatus::AwakeIdle | AgentStatus::Asleep | AgentStatus::Stopped
        ) && guard.state.current_run_id.is_none()
            && guard.queue.is_empty()
            && tasks.is_empty())
        {
            return Some("live_execution");
        }
        drop(tasks);
        drop(guard);
        if !self.inner.model_discovery_refreshes.lock().await.is_empty() {
            return Some("model_discovery");
        }
        if !self
            .inner
            .owned_task_handles
            .lock()
            .unwrap()
            .iter()
            .all(|task| task.is_finished())
        {
            return Some("owned_task_exit_pending");
        }
        {
            let mutation_tasks = self
                .inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned");
            if mutation_tasks.is_closed() {
                return Some("runtime_exiting");
            }
            if !mutation_tasks.all_finished() {
                return Some("mutation_exit_pending");
            }
        }
        if self.inner.execution_admission.has_in_flight_or_closed() {
            return Some("in_flight_admission");
        }
        None
    }

    /// The Host coordinator must retain this agent's owner reservation.
    pub(crate) async fn admit_idle_cleanup_reserved<T>(
        &self,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        // Stop refresh admission without waiting under the mutation owner.
        // Rejection drops this guard and leaves the observer available.
        let _resources = self.quiesce_resource_refresh()?;
        let guard = self.inner.agent.lock().await;
        let tasks = self.inner.task_handles.lock().await;
        anyhow::ensure!(
            !self
                .inner
                .shutdown_requested
                .load(std::sync::atomic::Ordering::SeqCst),
            "agent_cleanup_runtime_exiting"
        );
        anyhow::ensure!(
            matches!(
                guard.state.status,
                AgentStatus::AwakeIdle | AgentStatus::Asleep | AgentStatus::Stopped
            ) && guard.state.current_run_id.is_none()
                && guard.queue.is_empty()
                && tasks.is_empty(),
            "agent_cleanup_blocked: live_execution"
        );
        anyhow::ensure!(
            self.inner.model_discovery_refreshes.lock().await.is_empty(),
            "agent_cleanup_blocked: model_discovery"
        );
        anyhow::ensure!(
            self.inner
                .owned_task_handles
                .lock()
                .unwrap()
                .iter()
                .all(|task| task.is_finished()),
            "agent_cleanup_blocked: owned_task_exit_pending"
        );
        anyhow::ensure!(
            self.inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned")
                .all_finished(),
            "agent_cleanup_blocked: mutation_exit_pending"
        );
        let closing = self.inner.execution_admission.try_close()?;
        drop(tasks);
        drop(guard);
        let admitted = admit()?;
        closing.commit();
        self.close_mutation_admission();
        self.inner
            .shutdown_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.notify.notify_one();
        Ok(admitted)
    }

    /// Temporarily excludes new execution admission while checking that the
    /// loaded runtime is idle and executing an in-place promote commit under
    /// the host's mutation reservation. Unlike deletion/retirement, dropping
    /// the admission guard automatically reopens execution admission without
    /// shutting down or restarting the runtime instance.
    pub(crate) async fn admit_idle_promote_reserved<T>(
        &self,
        admit: impl FnOnce() -> std::result::Result<T, crate::host::PublicAgentError>,
    ) -> std::result::Result<T, crate::host::PublicAgentError> {
        let agent_id = self.inner.mutation_owner.agent_id().to_owned();
        let blocked = |blocker: &str, reason: &str| crate::host::PublicAgentError::PromoteBlocked {
            agent_id: agent_id.clone(),
            blocker: blocker.to_owned(),
            reason: reason.to_owned(),
        };
        let guard = self.inner.agent.lock().await;
        let tasks = self.inner.task_handles.lock().await;
        if self
            .inner
            .shutdown_requested
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(blocked(
                "runtime_exiting",
                "target agent runtime is shutting down",
            ));
        }
        if !(matches!(
            guard.state.status,
            AgentStatus::AwakeIdle | AgentStatus::Asleep | AgentStatus::Stopped
        ) && guard.state.current_run_id.is_none()
            && guard.queue.is_empty()
            && tasks.is_empty())
        {
            return Err(blocked(
                "live_execution",
                "target agent is currently executing or has queued or active work",
            ));
        }
        if !self
            .inner
            .owned_task_handles
            .lock()
            .unwrap()
            .iter()
            .all(|task| task.is_finished())
        {
            return Err(blocked(
                "owned_task_exit_pending",
                "target agent has an owned task still exiting",
            ));
        }
        if !self
            .inner
            .mutation_tasks
            .lock()
            .expect("mutation tasks poisoned")
            .all_finished()
        {
            return Err(blocked(
                "mutation_exit_pending",
                "target agent has an in-flight state mutation",
            ));
        }
        let _closing = self.inner.execution_admission.try_close().map_err(|_| {
            blocked(
                "in_flight_admission",
                "target agent has an in-flight execution admission",
            )
        })?;
        drop(tasks);
        drop(guard);
        admit()
    }

    // Physical instance retirement never acknowledges or changes durable facts.
    pub(crate) async fn retire_instance_locally(&self, reason: &str) {
        // Keep the ACP retirement future off this frame: retirement is awaited
        // from deep recovery chains, and inlining resident session state would
        // grow every frame above it.
        Box::pin(self.retire_acp_session(reason)).await;
        // Complete the only await before taking responsibility for local exit.
        let handle = self.inner.agent.lock().await.current_run_abort.clone();
        self.close_execution_admission();
        self.inner.notify.notify_one();
        if let Some(handle) = handle {
            if !handle.token.is_cancelled() {
                if let Ok(mut abort_reason) = handle.reason.lock() {
                    *abort_reason = reason.to_string();
                }
                handle.token.cancel();
            }
        }
    }

    pub(crate) fn register_original_loop_monitor(
        &self,
        original: tokio::task::AbortHandle,
    ) -> Result<()> {
        if let Some(registered) = self.inner.original_loop_monitor.get() {
            anyhow::ensure!(
                registered.id() == original.id(),
                "runtime instance already has another loop monitor"
            );
            return Ok(());
        }
        self.inner
            .original_loop_monitor
            .set(original)
            .map_err(|_| anyhow::anyhow!("original runtime loop monitor raced registration"))
    }

    pub(crate) fn matches_original_loop_monitor(
        &self,
        original: &tokio::task::AbortHandle,
    ) -> bool {
        self.inner
            .original_loop_monitor
            .get()
            .is_some_and(|registered| registered.id() == original.id())
    }

    /// The Host has joined this exact original loop. Only local capabilities
    /// expire here; canonical State and terminal settlement stay with writers.
    pub(crate) async fn acknowledge_joined_runtime_loop_exit(
        &self,
        exit: &crate::host::JoinedRuntimeLoopExit,
    ) -> Result<()> {
        anyhow::ensure!(
            exit.matches(self),
            "loop exit is not this closed runtime instance"
        );
        let mut agent = self.inner.agent.lock().await;
        self.inner
            .original_loop_exit_observed
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = agent.current_run_abort.take() {
            handle.token.cancel();
        }
        Ok(())
    }

    pub(crate) async fn request_service_shutdown(&self) -> Result<()> {
        self.retire_instance_locally("daemon_shutdown").await;
        let outcome = super::scheduler_executor::SchedulerDecisionExecutor::new(self)
            .request_shutdown(super::scheduler_executor::ShutdownReason::DaemonShutdown)
            .await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "runtime_service_shutdown_requested",
            serde_json::json!({
                "aborted_run_id": &outcome.aborted_run_id,
                "status": outcome.status,
                "current_run_id": &outcome.current_run_id,
            }),
        ))
        .await?;
        if let Some(run_id) = outcome.aborted_run_id {
            self.append_original_audit_event(AuditEvent::legacy(
                "current_run_aborted",
                serde_json::json!({
                    "agent_id": self.agent_id().await?,
                    "run_id": run_id,
                    "mode": "shutdown",
                    "reason": "daemon_shutdown",
                }),
            ))
            .await?;
        }
        self.inner.notify.notify_one();
        Ok(())
    }

    pub async fn agent_state(&self) -> Result<AgentState> {
        let mut state = self
            .read_resident_agent(|guard| {
                let _clone = attribution::AGENT_CLONE.start();
                guard.state.clone()
            })
            .await?;
        self.project_provider_cooldown_wait(&mut state);
        Ok(state)
    }

    fn project_provider_cooldown_wait(&self, state: &mut AgentState) {
        state.provider_cooldown_wait = self
            .inner
            .provider_cooldown_wait
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if state.provider_cooldown_wait.is_none()
            && state.current_run_id.is_none()
            && state.pending > 0
            && state.status != crate::types::AgentStatus::Stopped
        {
            state.provider_cooldown_wait = self.parked_provider_wait(state);
        }
    }

    /// Internal consumers retain only this publication's State, never its Root
    /// or the mutable RuntimeAgent. Unknown outcomes keep the original fence.
    pub(crate) async fn capture_committed_state(&self) -> Result<Arc<AgentState>> {
        loop {
            match self.inner.mutation_owner.capture() {
                Ok(Some(root)) => {
                    anyhow::ensure!(
                        root.state.id == self.inner.mutation_owner.agent_id()
                            && root.token.identity_incarnation == self.inner.identity_incarnation,
                        "current State publication scope differs"
                    );
                    return Ok(root.state.clone());
                }
                Ok(None) => anyhow::bail!("current State publication is unavailable"),
                Err(super::mutation_owner::MutationOwnerError::NeedsReconcile(_)) => {
                    self.reconcile_posture_observation().await?;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(crate) async fn workspace_entry_by_id(
        &self,
        workspace_id: &str,
    ) -> Result<Option<WorkspaceEntry>> {
        let Some(bridge) = self.inner.host_bridge.as_ref() else {
            return Ok(None);
        };
        bridge.workspace_entry_by_id(workspace_id).await
    }

    pub(crate) async fn current_closure_decision(&self) -> Result<ClosureDecision> {
        self.current_closure_decision_with_runtime_error(None).await
    }

    pub async fn current_closure(&self) -> Result<Option<ClosureDecision>> {
        let mutation = self.begin_mutation().await?;
        if mutation.state.current_run_id.is_some()
            || mutation.state.pending > 0
            || mutation.state.has_pending_wake()
        {
            return Ok(None);
        }
        let read = mutation.capture_scheduler_read(
            &super::resident_work::WorkCaptureRequest::current(),
            self.now(),
        )?;
        Ok(Some(Self::closure_decision_from_projection(
            &read.state,
            &read.projection,
            None,
        )?))
    }

    pub async fn wait_for_closure(&self) -> Result<ClosureDecision> {
        loop {
            if let Some(closure) = self.current_closure().await? {
                return Ok(closure);
            }
            tokio::select! {
                _ = self.inner.notify.notified() => {}
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
            }
        }
    }

    pub(crate) async fn current_closure_decision_with_runtime_error(
        &self,
        runtime_error_override: Option<bool>,
    ) -> Result<ClosureDecision> {
        let read = self.capture_scheduler_projection().await?;
        Self::closure_decision_from_projection(
            &read.state,
            &read.projection,
            runtime_error_override,
        )
    }

    pub(crate) async fn record_closure_decision_event(
        &self,
        runtime_error_override: Option<bool>,
    ) -> Result<ClosureDecision> {
        // The original QueueTerminal ACK can invalidate Input/Work. This
        // subsequent planning step prepares under its own owner reservation.
        let mut mutation = self.begin_mutation().await?;
        let read = mutation
            .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
            .await?;
        drop(mutation);
        let closure = Self::closure_decision_from_projection(
            &read.state,
            &read.projection,
            runtime_error_override,
        )?;
        self.append_original_audit_event(AuditEvent::legacy(
            "closure_decided",
            serde_json::json!({
                "agent_id": self.agent_id().await?,
                "closure": closure,
            }),
        ))
        .await?;
        Ok(closure)
    }

    pub async fn agent_summary(&self) -> Result<OwnedAgentSummaryRead> {
        // Fast path: return current agent summary.
        self.build_agent_summary().await
    }

    pub(crate) async fn lightweight_agent_state_projection(
        &self,
    ) -> Result<LightweightAgentStateProjection> {
        let root = self
            .capture_observer_root_async(&self.inner.runtime_db)
            .await?;
        let (read, identity, _) = self.roster_scheduler_from_root(&root)?;
        drop(root);
        let mut agent = read.state.as_ref().clone();
        self.project_provider_cooldown_wait(&mut agent);
        self.project_acp_model(&mut agent).await?;
        let posture_timer = attribution::POSTURE.start();
        let scheduling_posture = read.scheduling_posture.clone();
        drop(posture_timer);
        let closure_timer = attribution::CLOSURE.start();
        let closure = Self::closure_decision_from_projection(&agent, &read.projection, None)?;
        drop(closure_timer);
        let model = self.try_model_state_for(&agent)?;
        let tasks_timer = attribution::ACTIVE_TASKS.start();
        let active_task_count = read.projection.active_tasks.len();
        drop(tasks_timer);
        Ok(LightweightAgentStateProjection {
            identity,
            active_task_count,
            lifecycle: crate::types::AgentLifecycleHint::from_status(
                &agent.id,
                agent.status.clone(),
            ),
            model,
            agent,
            scheduling_posture,
            closure,
            work_queue: StateWorkQueue::default(),
        })
    }

    pub(crate) async fn agent_status_projection_for(
        &self,
        target: Option<&str>,
    ) -> Result<LightweightAgentStateProjection> {
        match target {
            Some(id) if id != self.instance_agent_id() => {
                self.inner
                    .host_bridge
                    .as_ref()
                    .context("agent status query has no host bridge")?
                    .agent_status_projection_for(id)
                    .await
            }
            _ => self.lightweight_agent_state_projection().await,
        }
    }

    /// Get a full AgentSummary for a different agent through the host bridge
    /// without starting an unloaded target runtime.
    pub async fn agent_summary_for(&self, agent_id: &str) -> Result<OwnedAgentSummaryRead> {
        let bridge = self
            .inner
            .host_bridge
            .as_ref()
            .ok_or_else(|| anyhow!("agent_summary_for: no host bridge available"))?;
        bridge.agent_summary_for(agent_id).await
    }

    async fn build_agent_summary(&self) -> Result<OwnedAgentSummaryRead> {
        let started_at = std::time::Instant::now();
        tracing::debug!(
            target: "holon::agent_summary",
            agent_id = self.inner.mutation_owner.agent_id(),
            phase = "initial_resources_start",
            "full agent summary read"
        );
        self.await_initial_resources().await;
        tracing::debug!(
            target: "holon::agent_summary",
            agent_id = self.inner.mutation_owner.agent_id(),
            phase = "initial_resources_done",
            elapsed_ms = started_at.elapsed().as_millis(),
            "full agent summary read"
        );
        let mut source_changes = 0usize;
        let (read, identity, metadata, resources) = loop {
            tracing::debug!(
                target: "holon::agent_summary",
                agent_id = self.inner.mutation_owner.agent_id(),
                phase = "prepare_resources_start",
                elapsed_ms = started_at.elapsed().as_millis(),
                "full agent summary read"
            );
            if let Err(error) = self.prepare_summary_instruction_resources().await {
                if source_changes < super::resource_refresh::RESOURCE_SOURCE_CHANGE_REPREPARES
                    && super::resource_refresh::is_resource_preparation_conflict(&error)
                {
                    source_changes += 1;
                    continue;
                }
                return Err(error);
            }
            tracing::debug!(
                target: "holon::agent_summary",
                agent_id = self.inner.mutation_owner.agent_id(),
                phase = "capture_scheduler_start",
                elapsed_ms = started_at.elapsed().as_millis(),
                "full agent summary read"
            );
            match self.capture_summary_scheduler().await {
                Ok(captured) => {
                    tracing::debug!(
                        target: "holon::agent_summary",
                        agent_id = self.inner.mutation_owner.agent_id(),
                        phase = "capture_scheduler_done",
                        elapsed_ms = started_at.elapsed().as_millis(),
                        "full agent summary read"
                    );
                    break captured;
                }
                Err(error)
                    if source_changes
                        < super::resource_refresh::RESOURCE_SOURCE_CHANGE_REPREPARES
                        && super::resource_refresh::is_resource_preparation_conflict(&error) =>
                {
                    // The published source moved between the typed preparation
                    // and the capture. Re-prepare on this bounded path instead
                    // of returning a stale view or holding an owner while the
                    // resources are refreshed.
                    source_changes += 1;
                    tracing::debug!(
                        source_changes,
                        "re-preparing the agent summary after the resource source changed"
                    );
                }
                Err(error) => return Err(error),
            }
        };
        let mut agent = read.state.as_ref().clone();
        self.project_provider_cooldown_wait(&mut agent);
        let active_task_count = read.projection.active_tasks.len();
        let model = self.try_model_state_for(&agent)?;
        let scheduling_posture = read.scheduling_posture;
        let closure = Self::closure_decision_from_projection(&agent, &read.projection, None)?;
        let (active_external_triggers, scheduling_material) =
            self.summary_triggers_from_capture(read.scheduling)?;
        let active_wait_conditions = read
            .active_waits
            .into_iter()
            .map(crate::types::WaitConditionSummary::from)
            .collect();
        let (
            execution,
            loaded_agents_md,
            skills,
            active_workspace_occupancy,
            active_children,
            recent_operator_notifications,
        ) = tokio::join!(
            async {
                let workspace = self.workspace_view_from_state(&agent)?;
                let execution = workspace::build_effective_execution(
                    &self.inner.storage,
                    ExecutionScopeKind::AgentTurn,
                    agent.execution_profile.clone(),
                    workspace,
                    &agent.attached_workspaces,
                );
                Ok::<_, anyhow::Error>(execution.snapshot())
            },
            async {
                Ok::<_, anyhow::Error>(crate::types::LoadedAgentsMdView::from(resources.guidance()))
            },
            async { Ok::<_, anyhow::Error>(resources.skills().clone()) },
            async {
                if let (Some(bridge), Some(entry)) = (
                    self.inner.host_bridge.as_ref(),
                    agent.active_workspace_entry.as_ref(),
                ) {
                    if let Some(occupancy_id) = entry.occupancy_id.as_deref() {
                        bridge.workspace_occupancy_by_id(occupancy_id)
                    } else {
                        Ok(None)
                    }
                } else {
                    Ok(None)
                }
            },
            async {
                if let Some(bridge) = self.inner.host_bridge.as_ref() {
                    bridge.child_summaries(&agent.id).await
                } else {
                    Ok(Vec::new())
                }
            },
            async { self.inner.storage.read_recent_operator_notifications(10) },
        );
        let execution = execution?;
        let loaded_agents_md = loaded_agents_md?;
        let skills = skills?;
        let active_workspace_occupancy = active_workspace_occupancy?;
        let active_children = active_children?;
        let recent_operator_notifications = recent_operator_notifications?;
        let token_usage = AgentTokenUsageSummary {
            total: TokenUsage::new(agent.total_input_tokens, agent.total_output_tokens),
            total_model_rounds: agent.total_model_rounds,
            last_turn: agent.last_turn_token_usage.clone(),
        };
        let summary = AgentSummary {
            identity,
            provider_cooldown_wait: agent.provider_cooldown_wait.clone(),
            lifecycle: crate::types::AgentLifecycleHint::from_status(
                &agent.id,
                agent.status.clone(),
            ),
            agent,
            scheduling_posture,
            active_task_count,
            model,
            token_usage,
            closure,
            execution,
            active_workspace_occupancy,
            loaded_agents_md,
            skills,
            active_children,
            active_wait_conditions,
            active_external_triggers,
            recent_operator_notifications,
            recent_brief_count: metadata.recent_brief_count,
            recent_event_count: metadata.recent_event_count,
        };
        crate::diagnostics::record_agent_summary_projection(started_at.elapsed());
        Ok(OwnedAgentSummaryRead::new(summary, scheduling_material).with_resources(resources))
    }

    pub async fn agent_list_entry(&self) -> Result<AgentListEntry> {
        let (agent, scheduling_posture) = match self.capture_scheduler_projection().await {
            Ok(read) => (read.state.as_ref().clone(), read.scheduling_posture.clone()),
            Err(error) => {
                let agent = self.agent_state().await?;
                tracing::warn!(agent_id=%agent.id, error=%error,
                    "failed to read agent posture for /agents/list; using unknown placeholder");
                (agent, crate::types::AgentPostureProjection::default())
            }
        };
        let model = self.model_state_for(&agent);
        let list_model: crate::types::AgentListModelSummary = (&model).into();
        let acp_model = if !agent.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(&agent);
            let request = self
                .runtime_db()
                .acp_model_request(&agent.id, self.instance_incarnation())
                .await?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            let last_confirmed = super::acp_model::LastConfirmedAcpState::from_session(
                agent.acp_session_state.as_deref(),
            );
            Some(self.live_acp_model_view(
                &agent.execution_driver,
                last_confirmed,
                request,
                cached_choices,
            ))
        } else {
            None
        };
        let runtime_model = holon_domain::RuntimeModelView::for_driver(
            &agent.execution_driver,
            &holon_domain::SlimAgentModelDto::from(&list_model),
            acp_model.as_ref(),
        );
        let identity = self.agent_identity_view().await?;
        let waiting_reason = super::lightweight_agent_list_waiting_reason(&agent);
        let attached_workspaces = self
            .inner
            .runtime_db
            .agent_secondary_workspace_list_entries(&agent);
        Ok(AgentListEntry {
            roster: Default::default(),
            observation: None,
            identity,
            lifecycle: crate::types::AgentLifecycleHint::from_status(
                &agent.id,
                agent.status.clone(),
            ),
            status: agent.status,
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id,
            waiting_reason,
            model: list_model,
            execution_driver: Some(agent.execution_driver),
            runtime_model: Some(runtime_model),
            active_workspace_entry: agent
                .active_workspace_entry
                .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces,
        })
    }

    pub async fn recent_events(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        self.inner.storage.read_recent_events(limit)
    }

    pub async fn recent_tasks(&self, limit: usize) -> Result<Vec<TaskRecord>> {
        self.inner.storage.read_recent_tasks(limit)
    }

    pub async fn active_tasks(&self, limit: usize) -> Result<Vec<TaskRecord>> {
        let read = self
            .capture_task_read(&super::task_reads::active_task_request())
            .await?;
        let selected = super::task_reads::active_task_records(&read.tasks)?
            .into_iter()
            .take(limit)
            .collect::<Vec<_>>();
        Ok(selected.into_iter().cloned().collect())
    }

    pub async fn recent_transcript(&self, limit: usize) -> Result<Vec<TranscriptEntry>> {
        self.inner.storage.read_recent_transcript(limit)
    }

    pub async fn transcript_entry_by_id(&self, entry_id: &str) -> Result<Option<TranscriptEntry>> {
        self.inner.storage.read_transcript_entry_by_id(entry_id)
    }

    pub(crate) async fn child_agent_observability(
        &self,
    ) -> Result<ChildAgentObservabilitySnapshot> {
        Ok(self.child_agent_summary_observation().await?.observability)
    }

    pub(crate) async fn child_agent_summary_observation(
        &self,
    ) -> Result<ChildAgentSummaryObservation> {
        let root = self
            .observer_ready_root_bounded(&self.inner.runtime_db)
            .await?;
        let root = if root.scheduling.is_none() {
            self.capture_observer_root_async(&self.inner.runtime_db)
                .await?
        } else {
            root
        };
        self.child_summary_from_root(&root, &self.inner.runtime_db)
    }

    #[cfg(test)]
    pub(crate) fn child_agent_observability_from_storage(
        storage: &AppStorage,
        state: &AgentState,
    ) -> Result<ChildAgentObservabilitySnapshot> {
        let projection = scheduler::SchedulerProjection::from_state(storage, state)?;
        let active_tasks = projection.active_tasks.iter().collect::<Vec<_>>();
        let closure = derive_closure_decision(ClosureFacts {
            runtime_error: projection.runtime_error,
            awaiting_operator_input: projection.current_work_item_waits_for_operator(),
            active_blocking_tasks: blocking_task_count(&active_tasks),
            active_waiting_intents: projection.active_waiting_intents,
            active_agent_waiting_intents: projection.active_agent_waiting_intents,
            active_timers: projection.active_timers,
            waiting_work_item_scheduling_state: projection.waiting_work_item_scheduling_state,
            work_signal: projection.try_work_reactivation_signal()?,
            turn_started: state.turn_index > 0,
            turn_in_progress: state.current_run_id.is_some(),
            turn_terminal_kind: state
                .last_turn_terminal
                .as_ref()
                .filter(|record| record.turn_index == state.turn_index)
                .map(|record| record.kind),
            runtime_posture: Some(if state.status == AgentStatus::Asleep {
                RuntimePosture::Sleeping
            } else {
                RuntimePosture::Awake
            }),
        })?;
        let briefs = storage.read_recent_briefs(16)?;
        build_child_agent_observability_with_active_tasks(
            state,
            closure.waiting_reason,
            &active_tasks,
            briefs.iter(),
        )
    }

    pub async fn latest_work_items(&self) -> Result<super::OwnedWorkItemsRead> {
        self.read_work_items_with_material(|| self.inner.runtime_db.work_items().latest_all())
    }

    pub async fn latest_work_items_for_agent(
        &self,
        agent_id: &str,
        limit: usize,
    ) -> Result<super::OwnedWorkItemsRead> {
        // Explicit durable history API, including arbitrary limits/foreign agents.
        // Ordinary loaded planning uses selected resident Work reads.
        self.read_work_items_with_material(|| {
            self.inner
                .runtime_db
                .work_items()
                .latest_for_agent(agent_id, limit)
        })
    }

    pub async fn latest_work_item(
        &self,
        work_item_id: &str,
    ) -> Result<Option<crate::types::WorkItemRecord>> {
        self.inner.runtime_db.work_items().latest(work_item_id)
    }

    pub async fn search_memory(
        &self,
        query: &str,
        limit: usize,
        include_all_workspaces: bool,
    ) -> Result<crate::memory::MemorySearchQueryResult> {
        let active_workspace_id = self
            .agent_state()
            .await?
            .active_workspace_entry
            .map(|entry| entry.workspace_id);
        let storage = self.inner.storage.clone();
        let query = query.to_string();
        tokio::task::spawn_blocking(move || {
            crate::memory::search_memory_query(
                &storage,
                &query,
                limit,
                active_workspace_id.as_deref(),
                include_all_workspaces,
            )
        })
        .await?
    }

    pub async fn search_memory_for_agents(
        &self,
        query: &str,
        limit: usize,
        include_all_workspaces: bool,
        agent_ids: &[String],
    ) -> Result<crate::memory::MemorySearchQueryResult> {
        let active_workspace_id = self
            .agent_state()
            .await?
            .active_workspace_entry
            .map(|entry| entry.workspace_id);
        let storage = self.inner.storage.clone();
        let query = query.to_string();
        let agent_ids = agent_ids.to_vec();
        tokio::task::spawn_blocking(move || {
            crate::memory::search_memory_query_for_agent_storages(
                &storage,
                &query,
                limit,
                active_workspace_id.as_deref(),
                include_all_workspaces,
                &agent_ids,
                &[],
                &[],
            )
        })
        .await?
    }

    /// Scope-aware snapshot read; `AnyAgentMessage` resolves `message:` refs
    /// owned by any agent and marks foreign hits as cross-agent evidence.
    pub(crate) async fn get_memory_snapshot_scoped(
        &self,
        source_ref: &str,
        scope: crate::memory::MemoryReadScope,
    ) -> Result<Option<crate::memory::MemoryGetResult>> {
        let active_workspace_id = self
            .agent_state()
            .await?
            .active_workspace_entry
            .map(|entry| entry.workspace_id);
        let storage = self.inner.storage.clone();
        let source_ref = source_ref.to_string();
        tokio::task::spawn_blocking(move || {
            crate::memory::get_memory_snapshot_scoped(
                &storage,
                &source_ref,
                active_workspace_id.as_deref(),
                scope,
            )
        })
        .await?
    }

    pub async fn get_memory(
        &self,
        source_ref: &str,
        max_chars: Option<usize>,
    ) -> Result<Option<crate::memory::MemoryGetResult>> {
        let active_workspace_id = self
            .agent_state()
            .await?
            .active_workspace_entry
            .map(|entry| entry.workspace_id);
        let storage = self.inner.storage.clone();
        let source_ref = source_ref.to_string();
        tokio::task::spawn_blocking(move || {
            crate::memory::get_memory(
                &storage,
                &source_ref,
                max_chars,
                active_workspace_id.as_deref(),
            )
        })
        .await?
    }

    pub async fn refresh_memory_index_for_changed_paths(
        &self,
        changed_paths: &[String],
    ) -> Result<()> {
        let storage = self.inner.storage.clone();
        let changed_paths = changed_paths.to_vec();
        tokio::task::spawn_blocking(move || {
            crate::memory::repair_memory_index_for_paths(&storage, &changed_paths)
        })
        .await?
    }

    pub async fn recent_timers(&self, limit: usize) -> Result<super::OwnedTimersRead> {
        Ok(self
            .capture_scheduling_records_read(limit)
            .await?
            .into_timers())
    }
    pub async fn latest_timer(&self, id: &str) -> Result<Option<super::OwnedTimerRead>> {
        self.acquire_timer_record_read(id)
            .await?
            .into_owned_record()
    }

    pub async fn set_model_override(
        &self,
        model_override: crate::config::ModelRouteRef,
        reasoning_effort: Option<String>,
    ) -> Result<crate::types::AgentModelState> {
        self.set_model_override_with_service_tier(model_override, reasoning_effort, None)
            .await
    }

    /// Validate that an explicit model override route resolves to a real
    /// provider endpoint before it is persisted.
    ///
    /// Write-time callers (`agent model set`) use this to reject unknown
    /// `provider@endpoint` pairs with a diagnosable error instead of accepting
    /// them and degrading to the default endpoint at execution time.
    pub async fn validate_model_override_route(
        &self,
        model_override: &crate::config::ModelRouteRef,
    ) -> Result<()> {
        let snap = self.inner.config_snapshot.load();
        snap.model_catalog
            .try_resolve_explicit_model_metadata(&snap.base_context_config, model_override)
            .map(|_| ())
            .map_err(anyhow::Error::from)
    }

    pub async fn set_model_override_with_service_tier(
        &self,
        model_override: crate::config::ModelRouteRef,
        reasoning_effort: Option<String>,
        service_tier: Option<crate::config::ServiceTier>,
    ) -> Result<crate::types::AgentModelState> {
        if let Some(tier) = service_tier {
            let snap = self.inner.config_snapshot.load();
            let route = snap
                .model_catalog
                .resolve_explicit_model_route(
                    &snap.base_context_config,
                    &model_override,
                    crate::config::ModelRouteCapability::Turn,
                )
                .ok_or_else(|| {
                    crate::config::ServiceTierValidationError::new(model_override.as_string())
                })?;
            route.validate_service_tier(tier)?;
        }
        if let Some(reasoning_effort) = reasoning_effort.as_deref() {
            let snap = self.inner.config_snapshot.load();
            if let Some(route) = snap.model_catalog.resolve_explicit_model_route(
                &snap.base_context_config,
                &model_override,
                crate::config::ModelRouteCapability::Turn,
            ) {
                route.validate_reasoning_effort(reasoning_effort)?;
            } else {
                tracing::debug!(
                    provider = model_override.provider.as_str(),
                    endpoint = model_override.endpoint.as_str(),
                    model = model_override.model,
                    "model override route not resolvable; skipping early reasoning effort validation"
                );
            }
        }
        let mut next_state = self.agent_state().await?;
        next_state.model_override = Some(model_override.clone());
        next_state.model_override_reasoning_effort = reasoning_effort.clone();
        next_state.model_override_service_tier = service_tier;
        let turn_in_progress = next_state.current_run_id.is_some();
        if !turn_in_progress {
            self.reconfigure_provider_for_state(&next_state).await?;
        }

        let model_state = self.model_state_for(&next_state);
        {
            let mut guard = self.begin_mutation().await?;
            guard.state.model_override = Some(model_override);
            guard.state.model_override_reasoning_effort = reasoning_effort;
            guard.state.model_override_service_tier = service_tier;
            guard.persist_state(&self.inner.storage).await?;
        }
        self.append_audit_event(
            if turn_in_progress {
                "agent_model_override_requested"
            } else {
                "agent_model_override_set"
            },
            to_json_value(&AgentModelOverrideAuditEvent::from_model_state(
                next_state.id,
                &model_state,
                turn_in_progress,
            )),
        )
        .await?;
        Ok(model_state)
    }

    pub async fn clear_model_override(&self) -> Result<crate::types::AgentModelState> {
        let mut next_state = self.agent_state().await?;
        next_state.model_override = None;
        next_state.model_override_reasoning_effort = None;
        next_state.model_override_service_tier = None;
        let turn_in_progress = next_state.current_run_id.is_some();
        if !turn_in_progress {
            self.reconfigure_provider_for_state(&next_state).await?;
        }

        let model_state = self.model_state_for(&next_state);
        {
            let mut guard = self.begin_mutation().await?;
            guard.state.model_override = None;
            guard.state.model_override_reasoning_effort = None;
            guard.state.model_override_service_tier = None;
            guard.persist_state(&self.inner.storage).await?;
        }
        self.append_audit_event(
            if turn_in_progress {
                "agent_model_override_clear_requested"
            } else {
                "agent_model_override_cleared"
            },
            to_json_value(&AgentModelOverrideAuditEvent::from_model_state(
                next_state.id,
                &model_state,
                turn_in_progress,
            )),
        )
        .await?;
        Ok(model_state)
    }

    /// Acquire exclusive or shared occupancy for a workspace execution root.
    /// In bridge mode this delegates to the shared `RuntimeRegistry`; in
    /// standalone mode occupancy tracking is unavailable so it returns `None`.
    async fn acquire_workspace_occupancy(
        &self,
        workspace_id: &str,
        execution_root_id: &str,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        match self.inner.host_bridge.as_ref() {
            Some(bridge) => {
                bridge
                    .acquire_workspace_occupancy(
                        workspace_id,
                        execution_root_id,
                        holder_agent_id,
                        access_mode,
                    )
                    .await
            }
            None => Ok(None),
        }
    }

    /// Release a previously acquired workspace occupancy.
    /// In standalone mode this is a no-op returning `None`.
    async fn release_workspace_occupancy(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        match self.inner.host_bridge.as_ref() {
            Some(bridge) => bridge.release_workspace_occupancy(occupancy_id).await,
            None => Ok(None),
        }
    }

    pub async fn attach_workspace(&self, workspace: &WorkspaceEntry) -> Result<()> {
        let _admission = self.execution_admission_lease()?;
        // Workspace cleanup is a mutation concern. Keep GET projections read-only while
        // opportunistically repairing stale attachments before applying a new binding.
        self.prune_stale_attached_workspaces().await?;
        let mut guard = self.begin_mutation().await?;
        if !guard
            .state
            .attached_workspaces
            .iter()
            .any(|id| id == &workspace.workspace_id)
        {
            guard
                .state
                .attached_workspaces
                .push(workspace.workspace_id.clone());
        }
        self.inner.storage.append_workspace_entry(workspace)?;
        guard.persist_state(&self.inner.storage).await?;
        let state = guard.state.clone();
        drop(guard);
        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_attached",
            serde_json::json!({
                "workspace_id": workspace.workspace_id,
                "workspace_anchor": workspace.workspace_anchor,
            }),
        ))
        .await?;
        self.sync_effective_skill_roots_for_state(&state).await?;
        Ok(())
    }

    pub async fn detach_workspace(&self, workspace_id: &str) -> Result<()> {
        let workspace_id = workspace_id.trim();
        if workspace_id.is_empty() {
            return Err(RuntimeError::validation(
                "workspace_id_required",
                "workspace_id is required",
            )
            .into());
        }
        let state = self.agent_state().await?;
        let canonical_agent_home_id = crate::types::agent_home_workspace_id(&state.id);
        if workspace_id == AGENT_HOME_WORKSPACE_ID || workspace_id == canonical_agent_home_id {
            let redundant_legacy_agent_home = workspace_id == AGENT_HOME_WORKSPACE_ID
                && state
                    .attached_workspaces
                    .iter()
                    .any(|id| id == AGENT_HOME_WORKSPACE_ID)
                && state
                    .attached_workspaces
                    .iter()
                    .any(|id| id == &canonical_agent_home_id)
                && !state
                    .active_workspace_entry
                    .as_ref()
                    .is_some_and(|entry| entry.workspace_id == AGENT_HOME_WORKSPACE_ID);
            if !redundant_legacy_agent_home {
                return Err(RuntimeError::validation(
                    "agent_home_not_detachable",
                    "AgentHome cannot be detached",
                )
                .into());
            }
        }
        if state
            .active_workspace_entry
            .as_ref()
            .is_some_and(|entry| entry.workspace_id == workspace_id)
        {
            self.activate_agent_home(WorkspaceAccessMode::SharedRead, None)
                .await?;
        }

        let detached_agent_id = {
            let mut guard = self.begin_mutation().await?;
            let before_len = guard.state.attached_workspaces.len();
            guard
                .state
                .attached_workspaces
                .retain(|id| id != workspace_id);
            if guard.state.attached_workspaces.len() == before_len {
                return Err(anyhow!(
                    "workspace {workspace_id} is not attached to agent {}",
                    guard.state.id
                ));
            }
            guard.persist_state(&self.inner.storage).await?;
            guard.state.id.clone()
        };

        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_detached",
            serde_json::json!({
                "agent_id": detached_agent_id,
                "workspace_id": workspace_id,
            }),
        ))
        .await?;
        Ok(())
    }

    /// Lazily remove stale entries from `attached_workspaces`.
    ///
    /// An entry is stale when its workspace ID is absent from the workspace
    /// registry, or when the registry entry's anchor path no longer exists on
    /// disk. The active workspace is always preserved, even if its anchor is
    /// currently invalid, to avoid silently clearing the execution context.
    ///
    /// Returns the list of workspace IDs that were pruned (empty if nothing
    /// changed). Each pruned ID emits a `workspace_detached` audit event with
    /// `reason: "stale_workspace_anchor"`.
    pub async fn prune_stale_attached_workspaces(&self) -> Result<Vec<String>> {
        let bridge = match self.inner.host_bridge.as_ref() {
            Some(b) => b,
            None => return Ok(Vec::new()), // no registry to check against
        };

        // Collect all needed state under a single agent lock acquisition.
        let (agent_id, canonical_agent_home_id, active_workspace_id, attached_ids): (
            String,
            String,
            Option<String>,
            Vec<String>,
        ) = {
            let guard = self.inner.agent.lock().await;
            let canonical = crate::types::agent_home_workspace_id(&guard.state.id);
            (
                guard.state.id.clone(),
                canonical,
                guard
                    .state
                    .active_workspace_entry
                    .as_ref()
                    .map(|e| e.workspace_id.clone()),
                guard.state.attached_workspaces.clone(),
            )
        };

        let mut stale_ids = Vec::new();
        for ws_id in &attached_ids {
            // Never prune the active workspace or AgentHome (virtual, may not be in registry).
            if Some(ws_id) == active_workspace_id.as_ref()
                || ws_id == AGENT_HOME_WORKSPACE_ID
                || ws_id == &canonical_agent_home_id
            {
                continue;
            }

            // Check registry: entry must exist and its anchor must be a real directory.
            // Skip entries with registry errors rather than aborting the entire prune.
            let entry = match bridge.workspace_entry_by_id(ws_id).await {
                Ok(e) => e,
                Err(_) => continue,
            };
            let is_stale = match &entry {
                None => true, // ID not in registry
                Some(e) => !e.workspace_anchor.is_dir(),
            };
            if is_stale {
                stale_ids.push(ws_id.clone());
            }
        }

        if stale_ids.is_empty() {
            return Ok(Vec::new());
        }

        // Remove stale IDs and persist.
        {
            let mut guard = self.begin_mutation().await?;
            let active_workspace_id = guard
                .state
                .active_workspace_entry
                .as_ref()
                .map(|entry| entry.workspace_id.clone());
            stale_ids.retain(|id| {
                active_workspace_id.as_ref() != Some(id)
                    && guard.state.attached_workspaces.contains(id)
            });
            guard
                .state
                .attached_workspaces
                .retain(|id| !stale_ids.contains(id));
            guard.persist_state(&self.inner.storage).await?;
        }

        for ws_id in &stale_ids {
            self.append_original_audit_event(AuditEvent::legacy(
                "workspace_detached",
                serde_json::json!({
                    "agent_id": &agent_id,
                    "workspace_id": ws_id,
                    "reason": "stale_workspace_anchor",
                }),
            ))
            .await?;
        }

        Ok(stale_ids)
    }

    pub(crate) async fn ensure_workspace_entry_for_path(
        &self,
        path: PathBuf,
    ) -> Result<WorkspaceEntry> {
        let normalized_anchor = crate::system::workspace::normalize_path(&path)?;
        if let Some(bridge) = self.inner.host_bridge.as_ref() {
            let workspace = bridge
                .ensure_workspace_entry(normalized_anchor.clone())
                .await?;
            return Ok(workspace);
        }
        if let Some(existing) = self
            .inner
            .storage
            .latest_workspace_entries()?
            .into_iter()
            .find(|entry| entry.workspace_anchor == normalized_anchor)
        {
            return Ok(existing);
        }
        let workspace = if normalized_anchor == self.inner.storage.data_dir() {
            crate::runtime::workspace::agent_home_workspace_entry(
                self.inner.storage.data_dir(),
                &self.agent_id().await?,
            )
        } else {
            WorkspaceEntry::new(
                crate::ids::deterministic_workspace_id(&normalized_anchor),
                normalized_anchor.clone(),
                normalized_anchor
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToString::to_string),
            )
        };
        Ok(workspace)
    }

    pub(crate) async fn attached_workspace_for_existing_git_worktree(
        &self,
        path: &Path,
    ) -> Result<Option<ExistingGitWorktreeWorkspace>> {
        let discovery = crate::system::workspace::discover_workspace_path(path)?;
        if discovery.projection_kind != WorkspaceProjectionKind::GitWorktreeRoot {
            return Ok(None);
        }
        let state = self.agent_state().await?;
        let workspace = self
            .inner
            .storage
            .latest_workspace_entries()?
            .into_iter()
            .find(|entry| {
                entry.workspace_anchor == discovery.workspace_anchor
                    && state
                        .attached_workspaces
                        .iter()
                        .any(|id| id == &entry.workspace_id)
            });
        Ok(workspace.map(|workspace| ExistingGitWorktreeWorkspace {
            suggested_isolation_label: discovery
                .execution_root
                .file_name()
                .and_then(|name| name.to_str())
                .map(ToString::to_string),
            workspace,
            worktree_root: discovery.execution_root,
        }))
    }

    pub(crate) async fn workspace_entry_for_use(
        &self,
        workspace_id: &str,
    ) -> Result<Option<WorkspaceEntry>> {
        if workspace_id == AGENT_HOME_WORKSPACE_ID {
            let agent_id = self.agent_id().await?;
            return Ok(Some(Self::agent_home_workspace_entry(
                self.inner.storage.data_dir(),
                &agent_id,
            )));
        }
        if let Some(existing) = self
            .inner
            .storage
            .latest_workspace_entries()?
            .into_iter()
            .find(|entry| entry.workspace_id == workspace_id)
        {
            return Ok(Some(existing));
        }
        self.workspace_entry_by_id(workspace_id).await
    }

    pub async fn activate_agent_home(
        &self,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
    ) -> Result<()> {
        let state = self.agent_state().await?;
        let workspace = Self::agent_home_workspace_entry(self.inner.storage.data_dir(), &state.id);
        let execution_root = crate::system::workspace::normalize_path(&workspace.workspace_anchor)?;
        let selected_cwd = resolve_enter_cwd(&execution_root, cwd.as_deref())?;
        let execution_root_id = Self::build_execution_root_id(
            &workspace.workspace_id,
            WorkspaceProjectionKind::CanonicalRoot,
            &execution_root,
        )?;
        let previous_occupancy_id = state
            .active_workspace_entry
            .as_ref()
            .and_then(|entry| entry.occupancy_id.clone());
        let entry = ActiveWorkspaceEntry {
            workspace_id: workspace.workspace_id.clone(),
            workspace_anchor: workspace.workspace_anchor.clone(),
            execution_root_id: execution_root_id.clone(),
            execution_root: execution_root.clone(),
            projection_kind: WorkspaceProjectionKind::CanonicalRoot,
            access_mode,
            cwd: selected_cwd.clone(),
            occupancy_id: None,
            projection_metadata: None,
        };
        {
            let mut guard = self.begin_mutation().await?;
            workspace::canonicalize_agent_home_bindings(
                &mut guard.state,
                self.inner.storage.data_dir(),
                &state.id,
            )?;
            if !guard
                .state
                .attached_workspaces
                .iter()
                .any(|id| id == &workspace.workspace_id)
            {
                guard
                    .state
                    .attached_workspaces
                    .push(workspace.workspace_id.clone());
            }
            let known = self.inner.storage.latest_workspace_entries()?;
            if !known
                .iter()
                .any(|known| known.workspace_id == workspace.workspace_id)
            {
                self.inner.storage.append_workspace_entry(&workspace)?;
            }
            guard.state.active_workspace_entry = Some(entry);
            guard.state.worktree_session = None;
            guard.persist_state(&self.inner.storage).await?;
        }
        if let Some(occupancy_id) = previous_occupancy_id.as_deref() {
            let _ = self.release_workspace_occupancy(occupancy_id).await?;
        }
        let state = self.agent_state().await?;
        self.sync_effective_skill_roots_for_state(&state).await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_used",
            serde_json::json!({
                "workspace_id": workspace.workspace_id,
                "workspace_anchor": workspace.workspace_anchor,
                "execution_root_id": execution_root_id,
                "execution_root": execution_root,
                "projection_kind": WorkspaceProjectionKind::CanonicalRoot,
                "access_mode": access_mode,
                "cwd": selected_cwd,
            }),
        ))
        .await?;
        Ok(())
    }

    async fn persist_workspace_activation(
        &self,
        entry: &ActiveWorkspaceEntry,
        worktree_session: Option<WorktreeSession>,
        explicit_project_switch: bool,
    ) -> Result<()> {
        let mut guard = self.begin_mutation().await?;
        if guard.state.projection_recovery_pause.is_some() {
            anyhow::ensure!(
                explicit_project_switch
                    && super::workspace_recovery::confirmed_agent_home(&guard.state).is_some()
                    && entry.workspace_id != crate::types::agent_home_workspace_id(&guard.state.id),
                "projection recovery requires an explicit switch from confirmed AgentHome to a valid project root"
            );
            std::fs::read_dir(&entry.cwd).context("project cwd is not readable")?;
            guard.state.projection_recovery_pause = None;
        }
        if guard.state.active_workspace_entry.as_ref() != Some(entry) {
            guard.state.projection_dispatch_block = None;
        }
        if entry.workspace_id != crate::types::agent_home_workspace_id(&guard.state.id) {
            guard.state.projection_recovery_notice = None;
        }
        guard.state.active_workspace_entry = Some(entry.clone());
        guard.state.worktree_session = worktree_session;
        if let Err(error) = guard.persist_state(&self.inner.storage).await {
            // Finish only the acknowledged candidate; unknown SQL keeps both
            // the publication fence and its filesystem/occupancy resources.
            if !matches!(Box::pin(guard.reconcile_known_commit()).await, Ok(true)) {
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn enter_workspace(
        &self,
        workspace: &WorkspaceEntry,
        projection_kind: WorkspaceProjectionKind,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
        branch_name: Option<String>,
    ) -> Result<()> {
        self.enter_workspace_with_project_switch(
            workspace,
            projection_kind,
            access_mode,
            cwd,
            branch_name,
            false,
        )
        .await
    }

    pub(super) async fn enter_workspace_with_project_switch(
        &self,
        workspace: &WorkspaceEntry,
        projection_kind: WorkspaceProjectionKind,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
        branch_name: Option<String>,
        explicit_project_switch: bool,
    ) -> Result<()> {
        let _admission = self.execution_admission_lease()?;
        let agent_id = self.agent_id().await?;
        let existing_state = self.agent_state().await?;
        anyhow::ensure!(
            existing_state.projection_recovery_pause.is_none() || explicit_project_switch,
            "projection recovery requires an explicit SwitchWorkspace"
        );
        if !existing_state
            .attached_workspaces
            .iter()
            .any(|id| id == &workspace.workspace_id)
        {
            return Err(anyhow!(
                "workspace {} is not attached to agent {}",
                workspace.workspace_id,
                existing_state.id
            ));
        }
        crate::system::ensure_workspace_projection_allowed(
            &crate::system::HostLocalBoundary::from_parts(
                &existing_state.execution_profile,
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.projection_kind),
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.access_mode),
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.execution_root_id.clone()),
            ),
            projection_kind,
            "enter_workspace",
        )?;

        let normalized_anchor =
            crate::system::workspace::normalize_path(&workspace.workspace_anchor)?;
        let (execution_root, worktree_session, projection_metadata) = match projection_kind {
            WorkspaceProjectionKind::CanonicalRoot => (normalized_anchor.clone(), None, None),
            WorkspaceProjectionKind::GitWorktreeRoot => {
                let branch_name = branch_name
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| anyhow!("branch_name is required for git_worktree_root"))?;
                let seed = self.prepare_managed_worktree(&branch_name).await?;
                let session = WorktreeSession {
                    original_cwd: seed.original_cwd.clone(),
                    original_branch: seed.original_branch.clone(),
                    worktree_path: seed.worktree_path.clone(),
                    worktree_branch: seed.worktree_branch.clone(),
                };
                let metadata = WorkspaceProjectionMetadata::ManagedWorktree(
                    crate::types::ManagedWorktreeProjectionMetadata {
                        original_cwd: session.original_cwd.clone(),
                        original_branch: session.original_branch.clone(),
                        worktree_path: session.worktree_path.clone(),
                        worktree_branch: session.worktree_branch.clone(),
                    },
                );
                (session.worktree_path.clone(), Some(session), Some(metadata))
            }
        };
        let selected_cwd = resolve_enter_cwd(&execution_root, cwd.as_deref())?;
        let mut execution_root_id = Self::build_execution_root_id(
            &workspace.workspace_id,
            projection_kind,
            &execution_root,
        )?;
        if let Some(session) = worktree_session.as_ref() {
            let repository = self.inner.runtime_db.execution_root_entries();
            if let Some(previous) = repository.get(&execution_root_id)? {
                anyhow::ensure!(
                    previous.removed_at.is_some(),
                    "worktree path has a live registration"
                );
                execution_root_id =
                    format!("{execution_root_id}:{}", crate::ids::runtime_id("gen"));
            }
            let identity = self
                .worktree_registration_identity(session)
                .await?
                .context("new worktree lacks Git identity")?;
            repository.upsert(&ExecutionRootEntry {
                execution_root_id: execution_root_id.clone(),
                workspace_id: workspace.workspace_id.clone(),
                filesystem_path: execution_root.clone(),
                root_kind: projection_kind,
                worktree: Some(identity),
                created_at: chrono::Utc::now(),
                removed_at: None,
            })?;
        }
        let occupancy = self
            .acquire_workspace_occupancy(
                &workspace.workspace_id,
                &execution_root_id,
                &agent_id,
                access_mode,
            )
            .await?;
        let entry = ActiveWorkspaceEntry {
            workspace_id: workspace.workspace_id.clone(),
            workspace_anchor: workspace.workspace_anchor.clone(),
            execution_root_id: execution_root_id.clone(),
            execution_root: execution_root.clone(),
            projection_kind,
            access_mode,
            cwd: selected_cwd.clone(),
            occupancy_id: occupancy.as_ref().map(|record| record.occupancy_id.clone()),
            projection_metadata,
        };
        let previous_occupancy_id = existing_state
            .active_workspace_entry
            .as_ref()
            .and_then(|existing_entry| existing_entry.occupancy_id.clone());
        let new_occupancy_id = entry.occupancy_id.clone();
        let created_worktree = worktree_session.is_some();

        // Register the execution root in the durable registry so that
        // historical workspace:// URIs with ?root= can resolve even after
        // the agent switches to a different root.
        let execution_root_repo = self.inner.runtime_db.execution_root_entries();
        let existing_execution_root = execution_root_repo.get(&execution_root_id).ok().flatten();
        if let Err(error) = execution_root_repo.upsert(&ExecutionRootEntry {
            execution_root_id: execution_root_id.clone(),
            workspace_id: workspace.workspace_id.clone(),
            filesystem_path: execution_root.clone(),
            root_kind: projection_kind,
            worktree: existing_execution_root
                .as_ref()
                .and_then(|entry| entry.worktree.clone()),
            created_at: existing_execution_root
                .as_ref()
                .map(|entry| entry.created_at)
                .unwrap_or_else(chrono::Utc::now),
            removed_at: existing_execution_root
                .as_ref()
                .and_then(|entry| entry.removed_at),
        }) {
            tracing::warn!(
                execution_root_id,
                workspace_id = %workspace.workspace_id,
                error = %error,
                "failed to register execution root"
            );
        }

        let write_result = self
            .persist_workspace_activation(&entry, worktree_session, explicit_project_switch)
            .await;
        if let Err(error) = write_result {
            if crate::runtime_db::persistence_certainty(&error)
                != Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
            {
                return Err(error);
            }
            if let Some(occupancy_id) = new_occupancy_id.as_deref() {
                if previous_occupancy_id.as_deref() != Some(occupancy_id) {
                    let _ = self.release_workspace_occupancy(occupancy_id).await;
                }
            }
            if created_worktree {
                let _ = self
                    .rollback_unactivated_worktree(workspace, &execution_root_id)
                    .await;
            }
            return Err(error);
        }
        if let Some(previous_occupancy_id) = previous_occupancy_id.as_deref() {
            if new_occupancy_id.as_deref() != Some(previous_occupancy_id) {
                let _ = self
                    .release_workspace_occupancy(previous_occupancy_id)
                    .await?;
            }
        }
        let state = self.agent_state().await?;
        self.sync_effective_skill_roots_for_state(&state).await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_entered",
            serde_json::json!({
                "workspace_id": workspace.workspace_id,
                "workspace_anchor": workspace.workspace_anchor,
                "execution_root_id": execution_root_id,
                "execution_root": execution_root,
                "projection_kind": projection_kind,
                "access_mode": access_mode,
                "cwd": selected_cwd,
                "boundary": crate::system::HostLocalBoundary::from_parts(
                    &state.execution_profile,
                    Some(projection_kind),
                    Some(access_mode),
                    Some(execution_root_id),
                ).audit_metadata(),
            }),
        ))
        .await?;
        Ok(())
    }

    pub async fn enter_existing_git_worktree(
        &self,
        workspace: &WorkspaceEntry,
        worktree_root: PathBuf,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
    ) -> Result<()> {
        let _admission = self.execution_admission_lease()?;
        let execution_root = crate::system::workspace::normalize_path(&worktree_root)?;
        let base_execution_root_id = Self::build_execution_root_id(
            &workspace.workspace_id,
            WorkspaceProjectionKind::GitWorktreeRoot,
            &execution_root,
        )?;
        let execution_root_id = match self
            .inner
            .runtime_db
            .execution_root_entries()
            .get(&base_execution_root_id)?
        {
            Some(entry) if entry.removed_at.is_some() => {
                format!("{base_execution_root_id}:{}", crate::ids::runtime_id("gen"))
            }
            _ => base_execution_root_id,
        };
        self.enter_existing_git_worktree_with_id(
            workspace,
            worktree_root,
            access_mode,
            cwd,
            execution_root_id,
        )
        .await
    }

    pub(crate) async fn enter_existing_git_worktree_with_id(
        &self,
        workspace: &WorkspaceEntry,
        worktree_root: PathBuf,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
        execution_root_id: String,
    ) -> Result<()> {
        self.enter_existing_git_worktree_with_project_switch(
            workspace,
            worktree_root,
            access_mode,
            cwd,
            execution_root_id,
            false,
        )
        .await
    }

    pub(super) async fn enter_existing_git_worktree_with_project_switch(
        &self,
        workspace: &WorkspaceEntry,
        worktree_root: PathBuf,
        access_mode: WorkspaceAccessMode,
        cwd: Option<PathBuf>,
        execution_root_id: String,
        explicit_project_switch: bool,
    ) -> Result<()> {
        let agent_id = self.agent_id().await?;
        let existing_state = self.agent_state().await?;
        anyhow::ensure!(
            existing_state.projection_recovery_pause.is_none() || explicit_project_switch,
            "projection recovery requires an explicit SwitchWorkspace"
        );
        if !existing_state
            .attached_workspaces
            .iter()
            .any(|id| id == &workspace.workspace_id)
        {
            return Err(anyhow!(
                "workspace {} is not attached to agent {}",
                workspace.workspace_id,
                existing_state.id
            ));
        }
        crate::system::ensure_workspace_projection_allowed(
            &crate::system::HostLocalBoundary::from_parts(
                &existing_state.execution_profile,
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.projection_kind),
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.access_mode),
                existing_state
                    .active_workspace_entry
                    .as_ref()
                    .map(|entry| entry.execution_root_id.clone()),
            ),
            WorkspaceProjectionKind::GitWorktreeRoot,
            "enter_existing_git_worktree",
        )?;

        let execution_root = crate::system::workspace::normalize_path(&worktree_root)?;
        let selected_cwd = resolve_enter_cwd(&execution_root, cwd.as_deref())?;
        let occupancy = self
            .acquire_workspace_occupancy(
                &workspace.workspace_id,
                &execution_root_id,
                &agent_id,
                access_mode,
            )
            .await?;
        let entry = ActiveWorkspaceEntry {
            workspace_id: workspace.workspace_id.clone(),
            workspace_anchor: workspace.workspace_anchor.clone(),
            execution_root_id: execution_root_id.clone(),
            execution_root: execution_root.clone(),
            projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            access_mode,
            cwd: selected_cwd.clone(),
            occupancy_id: occupancy.as_ref().map(|record| record.occupancy_id.clone()),
            projection_metadata: Some(WorkspaceProjectionMetadata::ExistingGitWorktree(
                crate::types::ExistingGitWorktreeProjectionMetadata {
                    worktree_root: execution_root.clone(),
                },
            )),
        };
        let previous_occupancy_id = existing_state
            .active_workspace_entry
            .as_ref()
            .and_then(|existing_entry| existing_entry.occupancy_id.clone());
        let new_occupancy_id = entry.occupancy_id.clone();

        // Register the execution root in the durable registry.
        let execution_root_repo = self.inner.runtime_db.execution_root_entries();
        let existing_execution_root = execution_root_repo.get(&execution_root_id).ok().flatten();
        if let Err(error) = execution_root_repo.upsert(&ExecutionRootEntry {
            execution_root_id: execution_root_id.clone(),
            workspace_id: workspace.workspace_id.clone(),
            filesystem_path: execution_root.clone(),
            root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            worktree: existing_execution_root
                .as_ref()
                .and_then(|entry| entry.worktree.clone()),
            created_at: existing_execution_root
                .as_ref()
                .map(|entry| entry.created_at)
                .unwrap_or_else(chrono::Utc::now),
            removed_at: existing_execution_root
                .as_ref()
                .and_then(|entry| entry.removed_at),
        }) {
            tracing::warn!(
                execution_root_id,
                workspace_id = %workspace.workspace_id,
                error = %error,
                "failed to register execution root"
            );
        }

        let write_result = self
            .persist_workspace_activation(&entry, None, explicit_project_switch)
            .await;
        if let Err(error) = write_result {
            if crate::runtime_db::persistence_certainty(&error)
                != Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
            {
                return Err(error);
            }
            if let Some(occupancy_id) = new_occupancy_id.as_deref() {
                if previous_occupancy_id.as_deref() != Some(occupancy_id) {
                    let _ = self.release_workspace_occupancy(occupancy_id).await;
                }
            }
            return Err(error);
        }
        if let Some(previous_occupancy_id) = previous_occupancy_id.as_deref() {
            if new_occupancy_id.as_deref() != Some(previous_occupancy_id) {
                let _ = self
                    .release_workspace_occupancy(previous_occupancy_id)
                    .await?;
            }
        }
        let state = self.agent_state().await?;
        self.sync_effective_skill_roots_for_state(&state).await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_entered",
            serde_json::json!({
                "workspace_id": workspace.workspace_id,
                "workspace_anchor": workspace.workspace_anchor,
                "execution_root_id": execution_root_id,
                "execution_root": execution_root,
                "projection_kind": WorkspaceProjectionKind::GitWorktreeRoot,
                "access_mode": access_mode,
                "cwd": selected_cwd,
                "detected_kind": "existing_git_worktree",
                "ownership": "external",
                "boundary": crate::system::HostLocalBoundary::from_parts(
                    &state.execution_profile,
                    Some(WorkspaceProjectionKind::GitWorktreeRoot),
                    Some(access_mode),
                    Some(execution_root_id),
                ).audit_metadata(),
            }),
        ))
        .await?;
        Ok(())
    }

    pub(crate) async fn confirm_agent_home_recovery(
        &self,
        operator: String,
    ) -> Result<&'static str> {
        let _admission = self.execution_admission_lease()?;
        let mut guard = self.begin_mutation().await?;
        let state = guard.committed_state().clone();
        match state.projection_recovery_pause.as_ref() {
            None => return Ok("projection_recovery_not_paused"),
            Some(pause) if pause.agent_home_confirmed_at.is_some() => {
                return Ok("agent_home_already_confirmed");
            }
            Some(_) => {}
        }
        anyhow::ensure!(
            guard.current_run_abort.is_none(),
            "projection recovery cannot be confirmed while a resident run is in flight"
        );
        let db = self.inner.runtime_db.clone();
        let data_dir = self.inner.storage.data_dir().to_path_buf();
        let incarnation = self.inner.identity_incarnation;
        let commit = guard
            .commit_transition(crate::ids::audit_event_id(), move |_| {
                db.confirm_projection_recovery(&state, incarnation, &data_dir, &operator)
                    .map(|(_, commit)| commit)
            })
            .await?;
        self.apply_transition_commit(commit).await;
        self.inner.notify.notify_one();
        Ok("agent_home_confirmed")
    }

    pub async fn exit_workspace(&self) -> Result<()> {
        let _admission = self.execution_admission_lease()?;
        let state = self.agent_state().await?;
        if state.projection_recovery_pause.is_some() {
            return Ok(());
        }
        let Some(active_entry) = state.active_workspace_entry.clone() else {
            return Err(anyhow!("agent has no active workspace entry"));
        };

        self.activate_agent_home(WorkspaceAccessMode::SharedRead, None)
            .await?;
        self.append_original_audit_event(AuditEvent::legacy(
            "workspace_exited",
            serde_json::json!({
                "workspace_id": active_entry.workspace_id,
                "execution_root_id": active_entry.execution_root_id,
                "projection_kind": active_entry.projection_kind,
                "access_mode": active_entry.access_mode,
                "boundary": crate::system::HostLocalBoundary::from_parts(
                    &state.execution_profile,
                    Some(active_entry.projection_kind),
                    Some(active_entry.access_mode),
                    Some(active_entry.execution_root_id.clone()),
                ).audit_metadata(),
            }),
        ))
        .await?;
        Ok(())
    }

    pub(super) fn transition_to_sleep(
        &self,
        duration_ms: Option<u64>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + '_>> {
        self.transition_to_sleep_with_runnable_override(duration_ms, true)
    }

    pub(super) fn transition_to_sleep_with_runnable_override(
        &self,
        duration_ms: Option<u64>,
        allow_runnable_work_override: bool,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + '_>> {
        // Keep the lifecycle transition state machine out of dispatch futures.
        Box::pin(self.transition_to_sleep_inner(duration_ms, allow_runnable_work_override))
    }

    async fn transition_to_sleep_inner(
        &self,
        duration_ms: Option<u64>,
        allow_runnable_work_override: bool,
    ) -> Result<()> {
        let sleeping_until = duration_ms.map(|duration_ms| {
            self.now()
                + chrono::Duration::milliseconds(i64::try_from(duration_ms).unwrap_or(i64::MAX))
        });
        if sleeping_until.is_none() && allow_runnable_work_override {
            if let Some((work_item, generation, reason)) =
                self.indefinite_sleep_runnable_work().await?
            {
                let state = Box::new(self.inner.agent.lock().await.state.clone());
                let decision = super::scheduler::SchedulerDecision::new(
                    super::scheduler::SchedulerDecisionKind::EmitSystemTick,
                    reason,
                )
                .boundary(super::scheduler::SchedulerBoundary::LifecycleSleep.as_str())
                .model_reentry(true)
                .work_item_id(work_item.id.clone())
                .evidence("lifecycle_sleep_overridden_by_runnable_work");
                self.emit_system_tick_from_work_queue(
                    &work_item,
                    generation,
                    reason,
                    Some(&decision),
                )
                .await?;
                self.append_original_audit_event(AuditEvent::legacy(
                    "scheduler_posture_decision",
                    serde_json::json!({
                        "boundary": "lifecycle_sleep",
                        "reason": "sleep_overridden_runnable_work",
                        "previous_status": state.status,
                        "next_status": state.status,
                        "evidence": [
                            format!("previous_run_id={:?}", state.current_run_id),
                            "sleeping_until=None".to_string(),
                            format!("work_item_id={}", work_item.id),
                            format!("work_queue_reason={reason}"),
                            "work_item_scheduling_state=Runnable".to_string(),
                        ],
                    }),
                ))
                .await?;
                self.append_state_changed_events(state.as_ref()).await?;
                return Ok(());
            }
        }
        let Some(transition) = super::scheduler_executor::SchedulerDecisionExecutor::new(self)
            .transition_to_sleep(
                sleeping_until,
                super::scheduler_executor::SleepTransitionBoundary::LifecycleSleep,
            )
            .await?
        else {
            return Ok(());
        };
        if transition.posture_changed {
            self.append_state_changed_events(&transition.state).await?;
        }
        if sleeping_until.is_none() {
            self.observe_indefinite_sleep_without_wake_source(&transition.state)
                .await?;
        }
        if let (Some(duration_ms), Some(sleeping_until)) = (duration_ms, sleeping_until) {
            self.spawn_session_sleep_wake(duration_ms, sleeping_until);
        }
        Ok(())
    }

    async fn observe_indefinite_sleep_without_wake_source(&self, state: &AgentState) -> Result<()> {
        let mut owner = self.begin_mutation().await?;
        // This warning describes the committed transition, not a newer posture.
        if &owner.state != state {
            return Ok(());
        }
        // A related metadata ACK can invalidate Scheduling during the turn.
        // This original observation prepares its view; ordinary captures stay pure.
        let read = owner
            .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
            .await?;
        drop(owner);
        let projection = &read.projection;
        let has_runnable_work = projection.work_reactivation_work_item().is_some();
        let has_queue_entries = projection.queue_len > 0 || projection.queued_work_items > 0;
        let has_pending_task = !projection.active_tasks.is_empty();
        let has_wake_source = has_queue_entries
            || has_runnable_work
            || projection.active_waiting_intents > 0
            || has_pending_task
            || projection.active_timers > 0
            || projection.pending_wake_hint
            || projection.has_interrupted_replay;
        if state.status != AgentStatus::Asleep || state.sleeping_until.is_some() || has_wake_source
        {
            return Ok(());
        }

        self.append_original_audit_event(AuditEvent::legacy(
            "orphan_sleep_observed",
            serde_json::json!({
                "agent_id": state.id,
                "sleeping_until": state.sleeping_until,
                "evidence": [
                    "indefinite_sleep".to_string(),
                    "queue_len=0".to_string(),
                    "queued_work_items=0".to_string(),
                    "active_waiting_intents=0".to_string(),
                    "active_tasks=0".to_string(),
                    "active_timers=0".to_string(),
                    "pending_wake_hint=false".to_string(),
                    "has_interrupted_replay=false".to_string(),
                ],
                "severity": "warning",
            }),
        ))
        .await?;
        Ok(())
    }

    async fn indefinite_sleep_runnable_work(
        &self,
    ) -> Result<Option<(crate::types::WorkItemRecord, Option<u64>, &'static str)>> {
        let mut owner = self.begin_mutation().await?;
        let read = owner
            .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
            .await?;
        drop(owner);
        let Some((work_item, mode, generation)) = read
            .projection
            .work_reactivation_work_item_with_generation()
        else {
            return Ok(None);
        };
        Ok(Some((
            work_item.clone(),
            generation,
            match mode {
                crate::types::WorkReactivationMode::ContinueActive => "continue_active",
                crate::types::WorkReactivationMode::ActivateQueued => "queued_available",
            },
        )))
    }

    fn spawn_session_sleep_wake(
        &self,
        duration_ms: u64,
        sleeping_until: chrono::DateTime<chrono::Utc>,
    ) {
        let runtime = self.clone();
        let handle = tokio::spawn(async move {
            runtime.inner.clock.sleep_until(sleeping_until).await;
            let should_wake = {
                let guard = runtime.inner.agent.lock().await;
                guard.state.status == AgentStatus::Asleep
                    && guard.state.sleeping_until == Some(sleeping_until)
            };
            if !should_wake {
                return;
            }

            let mut message = MessageEnvelope::new(
                match runtime.agent_id().await {
                    Ok(agent_id) => agent_id,
                    Err(_) => return,
                },
                MessageKind::SystemTick,
                MessageOrigin::System {
                    subsystem: "sleep_duration".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: format!("sleep duration elapsed after {duration_ms}ms"),
                },
            )
            .with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            );
            message.metadata = Some(serde_json::json!({
                "sleep_wait": {
                    "duration_ms": duration_ms,
                    "sleeping_until": sleeping_until,
                }
            }));
            let _ = runtime
                .append_original_audit_event(AuditEvent::legacy(
                    "system_tick_emitted",
                    serde_json::json!({
                        "subsystem": "sleep_duration",
                        "sleep_wait": message
                            .metadata
                            .as_ref()
                            .and_then(|value| value.get("sleep_wait"))
                            .cloned(),
                    }),
                ))
                .await;
            let _ = runtime.enqueue(message).await;
        });
        self.track_owned_task(handle);
    }

    pub(super) async fn agent_id(&self) -> Result<String> {
        Ok(self.inner.mutation_owner.agent_id().to_owned())
    }
}

#[cfg(test)]
fn active_child_tasks<'a>(agent_id: &str, tasks: &'a [TaskRecord]) -> Vec<&'a TaskRecord> {
    tasks
        .iter()
        .filter(|task| {
            task.agent_id == agent_id && !task_state_reducer::is_terminal_task_status(&task.status)
        })
        .collect()
}

fn child_blocked_reason(
    agent_status: &AgentStatus,
    active_tasks: &[&TaskRecord],
) -> Option<ChildAgentBlockedReason> {
    let blocking_tasks = blocking_tasks(active_tasks);
    let reason = if blocking_tasks
        .iter()
        .any(|task| matches!(task.status, TaskStatus::Cancelling))
    {
        Some(ChildAgentBlockedReason::ManagedTaskCancelling)
    } else if blocking_tasks
        .iter()
        .any(|task| matches!(task.status, TaskStatus::Running))
    {
        Some(ChildAgentBlockedReason::ManagedTaskRunning)
    } else if blocking_tasks
        .iter()
        .any(|task| matches!(task.status, TaskStatus::Queued))
    {
        Some(ChildAgentBlockedReason::ManagedTaskQueued)
    } else {
        None
    };
    reason.or_else(|| {
        matches!(agent_status, AgentStatus::AwaitingTask)
            .then_some(ChildAgentBlockedReason::AwaitingManagedTask)
    })
}

#[cfg(test)]
pub(super) fn build_child_agent_observability(
    agent: &AgentState,
    waiting_reason: Option<WaitingReason>,
    latest_tasks: &[TaskRecord],
    briefs: &[BriefRecord],
) -> ChildAgentObservabilitySnapshot {
    let active_tasks = active_child_tasks(&agent.id, latest_tasks);
    build_child_agent_observability_with_active_tasks(
        agent,
        waiting_reason,
        &active_tasks,
        briefs.iter(),
    )
    .expect("test child observability")
}

pub(crate) fn build_child_agent_observability_with_active_tasks<'a>(
    agent: &AgentState,
    waiting_reason: Option<WaitingReason>,
    active_tasks: &[&TaskRecord],
    briefs: impl DoubleEndedIterator<Item = &'a BriefRecord> + Clone,
) -> Result<ChildAgentObservabilitySnapshot> {
    let blocked_reason = child_blocked_reason(&agent.status, &active_tasks);
    let phase = if agent.last_turn_terminal.is_some()
        && agent.current_run_id.is_none()
        && agent.pending == 0
        && active_tasks.is_empty()
    {
        ChildAgentPhase::Terminal
    } else if blocked_reason.is_some() {
        ChildAgentPhase::Blocked
    } else if agent.current_run_id.is_some() || agent.pending > 0 {
        ChildAgentPhase::Running
    } else if waiting_reason.is_some()
        || matches!(
            agent.status,
            AgentStatus::Asleep | AgentStatus::Booting | AgentStatus::AwakeIdle
        )
    {
        ChildAgentPhase::Waiting
    } else {
        ChildAgentPhase::Waiting
    };

    let progress = briefs
        .clone()
        .rev()
        .find(|brief| brief.kind == BriefKind::Ack);
    let result = briefs.rev().find(|brief| brief.kind.is_terminal());
    Ok(ChildAgentObservabilitySnapshot {
        phase,
        blocked_reason,
        waiting_reason,
        current_work_item_id: agent
            .working_memory
            .current_working_memory
            .current_work_item_id
            .clone(),
        work_summary: agent
            .working_memory
            .current_working_memory
            .work_summary
            .clone(),
        last_progress_brief: progress.map(|brief| brief.text.clone()),
        last_result_brief: result.map(|brief| brief.text.clone()),
    })
}

fn blocking_tasks<'a>(active_tasks: &[&'a TaskRecord]) -> Vec<&'a TaskRecord> {
    active_tasks
        .iter()
        .copied()
        .filter(|task| task.is_blocking())
        .collect()
}

#[cfg(test)]
fn blocking_task_count(active_tasks: &[&TaskRecord]) -> usize {
    blocking_tasks(active_tasks).len()
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "current_state_reads_tests.rs"]
mod current_state_reads_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[tokio::test]
    async fn sleep_boundaries_prepare_scheduling_after_related_metadata_ack() {
        use crate::runtime::{
            mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation},
            tests::support::{context_config, seed_bound_work_item, CountingProvider},
        };
        use tempfile::tempdir;

        async fn metadata_ack(runtime: &RuntimeHandle) {
            let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
            let identity = runtime
                .inner
                .runtime_db
                .agent_identities()
                .latest_for_mutation(&root.state.id)
                .unwrap()
                .unwrap();
            let mut reservations = vec![runtime.inner.mutation_owner.reserve().await.unwrap()];
            MutationReservation::begin_all(&mut reservations, crate::ids::audit_event_id())
                .unwrap();
            MutationReservation::committed_all(
                &mut reservations,
                vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                    identity: Some(Arc::new(identity)),
                    state: Some(root.state.clone()),
                }))],
            )
            .unwrap();
            let published = MutationReservation::publish_all_known(&mut reservations)
                .unwrap()
                .remove(0)
                .unwrap();
            assert_eq!(published.state, root.state);
            assert!(published.scheduling.is_none());
        }

        for runnable in [false, true] {
            let dir = tempdir().unwrap();
            let workspace = tempdir().unwrap();
            let provider = Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            });
            let runtime = RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                workspace.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                provider.clone(),
                "default".into(),
                context_config(),
            )
            .unwrap();
            if runnable {
                seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await;
            }
            let state = runtime.agent_state().await.unwrap();
            metadata_ack(&runtime).await;
            assert!(runtime.capture_scheduler_projection().await.is_err());
            let work = runtime.indefinite_sleep_runnable_work().await.unwrap();
            assert_eq!(work.is_some(), runnable);
            drop(work);
            assert_eq!(runtime.agent_state().await.unwrap(), state);

            metadata_ack(&runtime).await;
            assert!(runtime.capture_scheduler_projection().await.is_err());
            let mut stale = state.clone();
            stale.status = AgentStatus::Stopped;
            runtime
                .observe_indefinite_sleep_without_wake_source(&stale)
                .await
                .unwrap();
            assert!(runtime.capture_scheduler_projection().await.is_err());
            runtime
                .observe_indefinite_sleep_without_wake_source(&state)
                .await
                .unwrap();
            assert!(runtime.capture_scheduler_projection().await.is_ok());
            assert_eq!(runtime.agent_state().await.unwrap(), state);
            assert_eq!(*provider.calls.lock().await, 0);
        }
    }

    #[tokio::test]
    async fn orphan_sleep_presence_borrows_current_work_and_preserves_committed_state_gate() {
        use crate::runtime::tests::support::{
            context_config, seed_bound_work_item, CountingProvider,
        };
        use tempfile::tempdir;

        for runnable in [false, true] {
            let dir = tempdir().unwrap();
            let workspace = tempdir().unwrap();
            let provider = Arc::new(CountingProvider {
                calls: Mutex::new(0),
                reply: "unused",
            });
            let runtime = RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                workspace.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                provider.clone(),
                "default".into(),
                context_config(),
            )
            .unwrap();
            let current_work_item_id = if runnable {
                Some(seed_bound_work_item(&runtime, WorkItemState::Open, None, None).await)
            } else {
                None
            };
            {
                let mut mutation = runtime.begin_mutation().await.unwrap();
                mutation.state.status = AgentStatus::Asleep;
                mutation.state.current_run_id = None;
                mutation.state.sleeping_until = None;
                mutation.state.current_work_item_id = current_work_item_id;
                mutation
                    .persist_state(&runtime.inner.storage)
                    .await
                    .unwrap();
            }
            let state = runtime.agent_state().await.unwrap();
            let read = runtime.capture_scheduler_projection().await.unwrap();
            assert_eq!(read.state.as_ref(), &state);
            assert_eq!(
                read.projection
                    .current_work_item
                    .as_ref()
                    .map(|item| item.id.as_str()),
                state.current_work_item_id.as_deref()
            );
            assert_eq!(read.projection.queue_len, 0);
            assert_eq!(read.projection.queued_work_items, 0);
            assert!(read.projection.active_tasks.is_empty());
            assert_eq!(read.projection.active_waiting_intents, 0);
            assert_eq!(read.projection.active_timers, 0);
            assert!(!read.projection.pending_wake_hint);
            assert!(!read.projection.has_interrupted_replay);
            assert_eq!(
                read.projection.work_reactivation_work_item().is_some(),
                runnable
            );
            drop(read);
            let mut stale = state.clone();
            stale.status = AgentStatus::Stopped;
            runtime
                .observe_indefinite_sleep_without_wake_source(&stale)
                .await
                .unwrap();
            assert!(!runtime
                .storage()
                .read_recent_events(usize::MAX)
                .unwrap()
                .iter()
                .any(|event| event.kind == "orphan_sleep_observed"));
            runtime
                .observe_indefinite_sleep_without_wake_source(&state)
                .await
                .unwrap();
            let events = runtime.storage().read_recent_events(usize::MAX).unwrap();
            let warnings = events
                .iter()
                .filter(|event| event.kind == "orphan_sleep_observed")
                .collect::<Vec<_>>();
            assert_eq!(warnings.len(), usize::from(!runnable));
            assert_eq!(runtime.agent_state().await.unwrap(), state);
            assert_eq!(*provider.calls.lock().await, 0);
        }
    }

    fn workspace_test_git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn workspace_activation_known_publication_failure_preserves_root_and_occupancy() {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        runtime.wait_for_bootstrap().await.unwrap();
        runtime.control(ControlAction::Stop).await.unwrap();
        let roots = tempfile::tempdir().unwrap();
        let repo = roots.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        workspace_test_git(&repo, &["init", "-b", "main"]);
        workspace_test_git(&repo, &["config", "user.name", "Holon Test"]);
        workspace_test_git(&repo, &["config", "user.email", "holon-test@example.com"]);
        workspace_test_git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
        let workspace = host.ensure_workspace_entry(repo.clone()).unwrap();
        runtime.attach_workspace(&workspace).await.unwrap();
        runtime
            .enter_workspace(
                &workspace,
                WorkspaceProjectionKind::CanonicalRoot,
                WorkspaceAccessMode::ExclusiveWrite,
                None,
                None,
            )
            .await
            .unwrap();
        let previous_occupancy = runtime
            .agent_state()
            .await
            .unwrap()
            .active_workspace_entry
            .unwrap()
            .occupancy_id
            .unwrap();
        let mutations_before = runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "agent_state_mutated")
            .count();
        runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
        runtime
            .enter_workspace(
                &workspace,
                WorkspaceProjectionKind::GitWorktreeRoot,
                WorkspaceAccessMode::ExclusiveWrite,
                None,
                Some("known-publication".into()),
            )
            .await
            .unwrap();

        let state = runtime.agent_state().await.unwrap();
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), state);
        let entry = state.active_workspace_entry.as_ref().unwrap();
        let worktree = state.worktree_session.as_ref().unwrap();
        assert!(worktree.worktree_path.join(".git").is_file());
        assert_eq!(entry.execution_root, worktree.worktree_path);
        assert_eq!(
            workspace_test_git(&repo, &["rev-parse", "known-publication"]),
            workspace_test_git(&worktree.worktree_path, &["rev-parse", "HEAD"])
        );
        let occupancy_id = entry.occupancy_id.as_deref().unwrap();
        let occupancies = host.workspace_occupancies().unwrap();
        assert!(occupancies
            .iter()
            .find(|record| record.occupancy_id == occupancy_id)
            .unwrap()
            .released_at
            .is_none());
        assert!(occupancies
            .iter()
            .find(|record| record.occupancy_id == previous_occupancy)
            .unwrap()
            .released_at
            .is_some());
        assert!(runtime.inner.mutation_owner.capture().is_ok());
        assert_eq!(
            runtime
                .storage()
                .read_recent_events(100)
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == "agent_state_mutated")
                .count(),
            mutations_before + 1
        );
        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn existing_worktree_activation_known_publication_failure_preserves_occupancy() {
        let (_home, host, runtime) =
            crate::runtime::tests::support::host_backed_test_runtime().await;
        runtime.wait_for_bootstrap().await.unwrap();
        runtime.control(ControlAction::Stop).await.unwrap();
        let roots = tempfile::tempdir().unwrap();
        let repo = roots.path().join("repo");
        let worktree = roots.path().join("linked");
        std::fs::create_dir(&repo).unwrap();
        workspace_test_git(&repo, &["init", "-b", "main"]);
        workspace_test_git(&repo, &["config", "user.name", "Holon Test"]);
        workspace_test_git(&repo, &["config", "user.email", "holon-test@example.com"]);
        workspace_test_git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
        workspace_test_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "linked",
                worktree.to_str().unwrap(),
            ],
        );
        let workspace = host.ensure_workspace_entry(repo).unwrap();
        runtime.attach_workspace(&workspace).await.unwrap();
        let mutations_before = runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "agent_state_mutated")
            .count();
        runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
        runtime
            .enter_existing_git_worktree_with_id(
                &workspace,
                worktree.clone(),
                WorkspaceAccessMode::ExclusiveWrite,
                None,
                "existing-known-publication".into(),
            )
            .await
            .unwrap();

        let state = runtime.agent_state().await.unwrap();
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), state);
        let entry = state.active_workspace_entry.as_ref().unwrap();
        assert_eq!(entry.execution_root, worktree);
        assert!(worktree.join(".git").is_file());
        let occupancies = host.workspace_occupancies().unwrap();
        assert!(occupancies
            .iter()
            .find(|record| Some(&record.occupancy_id) == entry.occupancy_id.as_ref())
            .unwrap()
            .released_at
            .is_none());
        assert!(runtime.inner.mutation_owner.capture().is_ok());
        assert_eq!(
            runtime
                .storage()
                .read_recent_events(100)
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == "agent_state_mutated")
                .count(),
            mutations_before + 1
        );
        host.shutdown().await.unwrap();
    }

    async fn runtime_with_owned_run() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        RuntimeHandle,
        CancellationToken,
        Arc<StdMutex<String>>,
    ) {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(crate::provider::StubProvider::new("unused")),
            "default".into(),
            crate::runtime::tests::support::context_config(),
        )
        .unwrap();
        runtime
            .enqueue(
                MessageEnvelope::new(
                    "default",
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: Some("control".into()),
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "queued".into(),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::HttpControlPrompt,
                    AdmissionContext::ControlAuthenticated,
                ),
            )
            .await
            .unwrap();
        // Consume enqueue's notification so the retirement assertion is exact.
        runtime.inner.notify.notified().await;
        let token = CancellationToken::new();
        let reason = Arc::new(StdMutex::new("operator_aborted".to_string()));
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.state.status = AgentStatus::AwakeRunning;
        mutation.state.current_run_id = Some("owned-run".into());
        mutation.current_run_abort = Some(CurrentRunAbortHandle {
            run_id: "owned-run".into(),
            token: token.clone(),
            reason: reason.clone(),
        });
        mutation.persist_state(runtime.storage()).await.unwrap();
        drop(mutation);
        (home, workspace, runtime, token, reason)
    }

    #[tokio::test]
    async fn stop_retired_identity_only_closes_local_instance_without_publishing() {
        for reincarnated in [false, true] {
            let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
            let before = runtime.inner.agent.lock().await.state.clone();
            let observation = runtime.inner.mutation_owner.capture().unwrap().unwrap();
            let mut identity = crate::types::AgentIdentityRecord::new(
                "default",
                crate::types::AgentKind::Default,
                crate::types::AgentVisibility::Public,
                crate::types::AgentOwnership::SelfOwned,
                crate::types::AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            if reincarnated {
                identity.incarnation = runtime.instance_incarnation() + 1;
            } else {
                identity.status = crate::types::AgentRegistryStatus::Deleted;
            }
            runtime
                .runtime_db()
                .agent_identities()
                .upsert(&identity)
                .unwrap();
            let queue = runtime
                .runtime_db()
                .queue_entries()
                .recent(Some("default"), 100)
                .unwrap();
            let events = runtime.storage().read_recent_events(100).unwrap();
            let error = runtime.control(ControlAction::Stop).await.unwrap_err();
            assert!(error
                .downcast_ref::<state_mutation::RuntimeMutationIdentityRetired>()
                .is_some());
            assert!(token.is_cancelled());
            assert_eq!(*reason.lock().unwrap(), "agent_identity_retired");
            assert!(!runtime.accepts_execution_admission());
            assert!(runtime.spawn_owned_mutation(async {}).is_err());
            assert_eq!(runtime.inner.agent.lock().await.state, before);
            assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
            assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
            assert_eq!(
                runtime
                    .runtime_db()
                    .queue_entries()
                    .recent(Some("default"), 100)
                    .unwrap(),
                queue
            );
            assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
            assert_eq!(
                runtime
                    .inner
                    .mutation_owner
                    .capture()
                    .unwrap()
                    .unwrap()
                    .token,
                observation.token
            );
            tokio::time::timeout(Duration::from_secs(1), runtime.inner.notify.notified())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn service_shutdown_unknown_outcome_still_cancels_local_run_without_opening_gate() {
        for already_cancelled in [false, true] {
            let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
            if already_cancelled {
                *reason.lock().unwrap() = "agent_stopped".into();
                token.cancel();
            }
            let before = runtime.inner.agent.lock().await.state.clone();
            let mut mutation = runtime.begin_mutation().await.unwrap();
            mutation
                .commit_transition("unknown-before-shutdown".into(), |_scope| {
                    Err(anyhow!("lost SQL acknowledgement"))
                })
                .await
                .unwrap_err();
            drop(mutation);
            let key = match runtime.inner.mutation_owner.capture().unwrap_err() {
                mutation_owner::MutationOwnerError::NeedsReconcile(key) => key,
                error => panic!("unexpected owner error: {error}"),
            };
            let events = runtime.storage().read_recent_events(100).unwrap();
            runtime.request_service_shutdown().await.unwrap_err();
            assert!(token.is_cancelled());
            assert_eq!(
                *reason.lock().unwrap(),
                if already_cancelled {
                    "agent_stopped"
                } else {
                    "daemon_shutdown"
                }
            );
            assert!(!runtime.accepts_execution_admission());
            assert!(runtime.spawn_owned_mutation(async {}).is_err());
            assert_eq!(runtime.inner.agent.lock().await.state, before);
            assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
            assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
            assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
            assert!(
                matches!(runtime.inner.mutation_owner.capture(), Err(mutation_owner::MutationOwnerError::NeedsReconcile(current)) if current == key)
            );
            let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
            assert!(reservation.recovery().unwrap().unwrap().known.is_none());
            drop(reservation);
            tokio::time::timeout(Duration::from_secs(1), runtime.inner.notify.notified())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn stop_retired_identity_with_unknown_commit_preserves_original_fence() {
        for reincarnated in [false, true] {
            let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
            let before = runtime.inner.agent.lock().await.state.clone();
            let mut mutation = runtime.begin_mutation().await.unwrap();
            mutation
                .commit_transition("unknown-before-retirement".into(), |_scope| {
                    Err(anyhow!("lost SQL acknowledgement"))
                })
                .await
                .unwrap_err();
            drop(mutation);
            let key = match runtime.inner.mutation_owner.capture().unwrap_err() {
                mutation_owner::MutationOwnerError::NeedsReconcile(key) => key,
                error => panic!("unexpected owner error: {error}"),
            };
            let mut identity = crate::types::AgentIdentityRecord::new(
                "default",
                crate::types::AgentKind::Default,
                crate::types::AgentVisibility::Public,
                crate::types::AgentOwnership::SelfOwned,
                crate::types::AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            if reincarnated {
                identity.incarnation = runtime.instance_incarnation() + 1;
            } else {
                identity.status = crate::types::AgentRegistryStatus::Deleted;
            }
            runtime
                .runtime_db()
                .agent_identities()
                .upsert(&identity)
                .unwrap();
            let events = runtime.storage().read_recent_events(100).unwrap();
            let queue = runtime
                .runtime_db()
                .queue_entries()
                .recent(Some("default"), 100)
                .unwrap();
            let error = runtime.control(ControlAction::Stop).await.unwrap_err();
            assert!(error.to_string().contains("outcome is unknown"));
            assert!(error
                .downcast_ref::<state_mutation::RuntimeMutationIdentityRetired>()
                .is_none());
            assert!(token.is_cancelled());
            assert_eq!(*reason.lock().unwrap(), "agent_identity_retired");
            assert!(!runtime.accepts_execution_admission());
            assert!(runtime.spawn_owned_mutation(async {}).is_err());
            assert_eq!(runtime.inner.agent.lock().await.state, before);
            assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
            assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
            assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
            assert_eq!(
                runtime
                    .runtime_db()
                    .queue_entries()
                    .recent(Some("default"), 100)
                    .unwrap(),
                queue
            );
            assert!(
                matches!(runtime.inner.mutation_owner.capture(), Err(mutation_owner::MutationOwnerError::NeedsReconcile(current)) if current == key)
            );
            let reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
            assert!(reservation.recovery().unwrap().unwrap().known.is_none());
        }
    }

    #[tokio::test]
    async fn cancelled_shutdown_waiting_for_agent_lock_leaves_instance_open() {
        let (_home, _workspace, runtime, token, reason) = runtime_with_owned_run().await;
        let guard = runtime.inner.agent.lock().await;
        let before = guard.state.clone();
        let events = runtime.storage().read_recent_events(100).unwrap();
        let notified = runtime.inner.notify.notified();
        tokio::pin!(notified);
        assert!(futures_util::poll!(&mut notified).is_pending());
        {
            let shutdown = runtime.request_service_shutdown();
            tokio::pin!(shutdown);
            assert!(futures_util::poll!(&mut shutdown).is_pending());
            assert!(runtime.accepts_execution_admission());
            assert!(!token.is_cancelled());
            assert!(futures_util::poll!(&mut notified).is_pending());
        }
        assert!(runtime.accepts_execution_admission());
        assert!(runtime.spawn_owned_mutation(async {}).is_ok());
        assert!(!token.is_cancelled());
        assert_eq!(*reason.lock().unwrap(), "operator_aborted");
        assert_eq!(guard.state, before);
        assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), before);
        assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
        assert!(runtime.inner.mutation_owner.capture().is_ok());
        assert!(futures_util::poll!(&mut notified).is_pending());
    }

    fn task(id: &str, status: TaskStatus) -> TaskRecord {
        TaskRecord {
            id: id.into(),
            agent_id: "child".into(),
            kind: TaskKind::CommandTask,
            status,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        }
    }

    fn task_with_wait_policy(
        id: &str,
        status: TaskStatus,
        wait_policy: crate::types::TaskWaitPolicy,
    ) -> TaskRecord {
        let mut task = task(id, status);
        task.detail = Some(serde_json::json!({
            "wait_policy": wait_policy,
        }));
        task
    }

    #[test]
    fn child_blocked_reason_and_idle_waiting_defaults() {
        let queued = task_with_wait_policy(
            "queued",
            TaskStatus::Queued,
            crate::types::TaskWaitPolicy::Background,
        );
        let running = task_with_wait_policy(
            "running",
            TaskStatus::Running,
            crate::types::TaskWaitPolicy::Background,
        );
        let cancelling = task_with_wait_policy(
            "cancelling",
            TaskStatus::Cancelling,
            crate::types::TaskWaitPolicy::Background,
        );
        let active = vec![&queued, &running, &cancelling];

        assert_eq!(
            child_blocked_reason(&AgentStatus::AwakeRunning, &active),
            None,
            "case=awake_running_background_only"
        );
        assert_eq!(
            child_blocked_reason(&AgentStatus::AwaitingTask, &active),
            Some(ChildAgentBlockedReason::AwaitingManagedTask),
            "case=awaiting_task"
        );

        let mut agent = AgentState::new("child");
        agent.status = AgentStatus::AwakeIdle;
        let idle = build_child_agent_observability(&agent, None, &[], &[]);
        assert_eq!(idle.phase, ChildAgentPhase::Waiting, "case=idle_no_tasks");

        let with_bg = build_child_agent_observability(&agent, None, &[running], &[]);
        assert_ne!(
            with_bg.phase,
            ChildAgentPhase::Blocked,
            "case=idle_background_only"
        );
        assert_eq!(with_bg.blocked_reason, None, "case=idle_background_only");
    }

    #[test]
    fn child_observability_preserves_set_semantics_without_terminal_history() {
        let mut agent = AgentState::new("child");
        agent
            .working_memory
            .current_working_memory
            .current_work_item_id = Some("child-work".into());
        agent.working_memory.current_working_memory.work_summary = Some("child summary".into());
        let mut history = vec![];
        for status in [
            TaskStatus::Completed,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
            TaskStatus::Interrupted,
        ] {
            history.push(task("terminal", status));
        }
        let mut foreign = task("foreign", TaskStatus::Cancelling);
        foreign.agent_id = "other-owner".into();
        foreign.detail = Some(serde_json::json!({"child_agent_id": "child"}));
        history.push(foreign);

        for status in [
            AgentStatus::AwakeIdle,
            AgentStatus::AwaitingTask,
            AgentStatus::AwakeRunning,
        ] {
            agent.status = status;
            for tasks in [
                vec![],
                vec![task("queued", TaskStatus::Queued)],
                vec![
                    task("running", TaskStatus::Running),
                    task("queued", TaskStatus::Queued),
                ],
                vec![
                    task("cancelling", TaskStatus::Cancelling),
                    task("running", TaskStatus::Running),
                    task("queued", TaskStatus::Queued),
                ],
            ] {
                let expected = build_child_agent_observability(&agent, None, &tasks, &[]);
                assert_eq!(expected.current_work_item_id.as_deref(), Some("child-work"));
                assert_eq!(expected.work_summary.as_deref(), Some("child summary"));
                let mut all = history.clone();
                all.extend(tasks);
                all.reverse();
                assert_eq!(
                    build_child_agent_observability(&agent, None, &all, &[]),
                    expected
                );
            }
        }

        agent.status = AgentStatus::AwakeIdle;
        agent.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
            turn_id: "completed-turn".into(),
            turn_index: 1,
            kind: crate::types::TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 1,
        });
        let terminal = build_child_agent_observability(&agent, None, &history, &[]);
        assert_eq!(terminal.phase, ChildAgentPhase::Terminal);
        agent.pending = 1;
        assert_eq!(
            build_child_agent_observability(&agent, None, &history, &[]).phase,
            ChildAgentPhase::Running
        );
        agent.pending = 0;
        agent.current_run_id = Some("new-run".into());
        assert_eq!(
            build_child_agent_observability(&agent, None, &history, &[]).phase,
            ChildAgentPhase::Running
        );
    }

    #[test]
    fn storage_fallback_ignores_background_only_tasks_for_waiting_reason() {
        let temp = tempfile::tempdir().expect("tempdir");
        let storage = AppStorage::new_for_agent_for_test(temp.path().to_path_buf(), "child")
            .expect("storage");

        let mut agent = AgentState::new("child");
        agent.status = AgentStatus::AwakeIdle;
        storage
            .write_agent_for_fixture(&agent)
            .expect("write agent");
        storage
            .append_task(&task_with_wait_policy(
                "background",
                TaskStatus::Running,
                crate::types::TaskWaitPolicy::Background,
            ))
            .expect("append task");

        let snapshot =
            RuntimeHandle::child_agent_observability_from_storage(&storage, &agent).expect("view");

        assert_eq!(snapshot.blocked_reason, None);
        assert_eq!(snapshot.waiting_reason, None);
        assert_ne!(snapshot.phase, ChildAgentPhase::Blocked);
    }

    // --- resolve_enter_cwd: path escape safety ---

    #[test]
    fn resolve_enter_cwd_accepts_contained_paths_and_rejects_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        for subdir in [
            root.join("src").join("lib"),
            root.join("a").join("b"),
            root.join("sub"),
            outside.clone(),
        ] {
            std::fs::create_dir_all(&subdir).unwrap();
        }

        let abs_inside = root.join("src");
        for (case, input, expected) in [
            ("none_returns_root", None, root.clone()),
            (
                "relative_inside",
                Some(Path::new("src/lib")),
                root.join("src/lib"),
            ),
            (
                "absolute_inside",
                Some(abs_inside.as_path()),
                abs_inside.clone(),
            ),
            (
                "dotdot_within_root",
                Some(Path::new("a/b/../c")),
                root.join("a/b/../c"),
            ),
            (
                "exact_root_via_dotdot",
                Some(Path::new("sub/..")),
                root.join("sub/.."),
            ),
        ] {
            let result = resolve_enter_cwd(&root, input)
                .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"));
            assert_eq!(result, expected, "case={case}");
        }

        for (case, input) in [
            ("relative_escape", Path::new("../escape")),
            ("absolute_escape", outside.as_path()),
            ("multiple_dotdot_escape", Path::new("../../escape")),
        ] {
            let err = resolve_enter_cwd(&root, Some(input))
                .expect_err(&format!("case={case}: escaping path must be rejected"))
                .to_string();
            assert!(
                err.contains("escapes execution root"),
                "case={case}: unexpected error: {err}"
            );
        }
    }
}
