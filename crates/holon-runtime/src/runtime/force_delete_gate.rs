//! Read-only live-execution inspection and atomic admission fencing for
//! control-plane force delete (#5575).
//!
//! Unlike safe cleanup (`admit_idle_cleanup_reserved`), force delete permits
//! queued inputs, sleeping deadlines, timers, and pending wakes — while strictly
//! refusing any live running turn, unqualified task, or in-flight execution
//! admission. On rejection, every acquired `ClosedAdmission` guard drops without
//! committing so no partial fencing occurs.

use super::*;
use std::future::Future;
use std::pin::Pin;

#[derive(Clone)]
pub(crate) struct DeletionCommand {
    lease: Arc<control_cancellation::ControlJoinLease>,
    incarnation: u64,
}

impl DeletionCommand {
    pub(crate) fn lease_id(&self) -> &str {
        self.lease.lease_id()
    }
    pub(crate) fn stop(&self) {
        self.lease.cancel();
    }
    pub(crate) fn hand_off_to_deletion(&self) -> Result<()> {
        self.lease
            .original_command()?
            .context("unknown_execution: missing command producer")?
            .hand_off_to_deletion()
    }
    pub(crate) fn matches(&self, task: &TaskRecord, incarnation: u64) -> bool {
        self.incarnation == incarnation
            && self.lease.matches_task_generation(task)
            && self
                .lease
                .original_command()
                .ok()
                .flatten()
                .is_some_and(|producer| {
                    producer
                        .source_view()
                        .is_ok_and(|view| view.validate_original_generation(task).is_ok())
                })
    }
    pub(crate) fn exited(&self, agent: &str, incarnation: u64, task: &str) -> bool {
        self.lease.target_id() == task
            && self.lease.is_finished()
            && self
                .lease
                .original_command_process_exit()
                .is_some_and(|exit| {
                    exit.matches_lease(&self.lease)
                        && exit.scope().agent_id == agent
                        && exit.scope().identity_incarnation == incarnation
                        && exit.group_is_empty()
                })
    }
}

pub(crate) type DeletionCommands = std::collections::BTreeMap<(String, String), DeletionCommand>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveExecutionSnapshot {
    pub(crate) run_id: Option<String>,
    pub(crate) turn_id: Option<String>,
    pub(crate) live_task_ids: Vec<String>,
    pub(crate) exiting_or_in_flight: Option<&'static str>,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("force delete blocked by live execution on agent {agent_id}")]
pub(crate) struct LiveExecutionGateBlocked {
    pub(crate) agent_id: String,
    pub(crate) snapshot: LiveExecutionSnapshot,
}

impl RuntimeHandle {
    fn deletion_command(
        &self,
        agent: &str,
        task: &str,
        handle: &ManagedTaskHandle,
    ) -> Option<DeletionCommand> {
        let ManagedTaskHandle::Command(handle) = handle else {
            return None;
        };
        let lease = handle.control_lease.clone()?;
        let producer = lease.original_command().ok()??;
        let view = producer.source_view().ok()?;
        let address = view.address();
        if address.scope.agent_id != agent
            || address.scope.identity_incarnation != self.inner.identity_incarnation
            || address.owner_epoch != self.inner.mutation_owner.owner_epoch()
            || lease.target_id() != task
            || lease.is_finished()
            || lease.process_group.get()?.observe()
                != crate::system::process::RegisteredProcessGroupQuiescence::NonEmpty
        {
            return None;
        }
        Some(DeletionCommand {
            lease,
            incarnation: self.inner.identity_incarnation,
        })
    }
    /// Pure read-only inspection of live in-memory execution state on a loaded
    /// runtime. Never wakes, quiesces, closes admission, or mutates state.
    pub(crate) async fn peek_force_delete_live_execution(
        &self,
        durable: &mut crate::runtime_db::force_delete::DurableExecutionFacts,
    ) -> Option<LiveExecutionSnapshot> {
        let live_task_ids;
        let mut run_id = None;
        let mut turn_id = None;
        let mut exiting_or_in_flight = None;

        if self
            .inner
            .shutdown_requested
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            exiting_or_in_flight = Some("runtime_exiting");
        }
        {
            let guard = self.inner.agent.lock().await;
            let tasks = self.inner.task_handles.lock().await;
            if let Some(abort) = &guard.current_run_abort {
                run_id = Some(abort.run_id.clone());
            } else if let Some(id) = &guard.state.current_run_id {
                run_id = Some(id.clone());
            }
            let candidate =
                crate::runtime_db::deletion_admission::terminal_candidate(&guard.state).is_some();
            if let Some(id) = guard.state.current_turn_id.as_ref().filter(|_| !candidate) {
                turn_id = Some(id.clone());
            }
            if guard.state.status == AgentStatus::AwakeRunning
                || (!candidate && guard.state.current_execution_binding.is_some())
            {
                if run_id.is_none() && turn_id.is_none() && exiting_or_in_flight.is_none() {
                    exiting_or_in_flight = Some("live_execution");
                }
            }
            let mut ids = Vec::new();
            for (id, handle) in tasks.iter() {
                if durable
                    .active_command_tasks
                    .iter()
                    .any(|(task, _)| task == id)
                    && self
                        .deletion_command(&durable.agent_id, id, handle)
                        .is_some_and(|command| {
                            self.storage()
                                .latest_task_record(id)
                                .ok()
                                .flatten()
                                .is_some_and(|row| {
                                    row.agent_id == durable.agent_id
                                        && command.matches(&row, durable.incarnation)
                                })
                        })
                {
                    durable.active_command_tasks.retain(|(task, _)| task != id);
                } else {
                    ids.push(id.clone());
                }
            }
            ids.sort();
            live_task_ids = ids;
        }
        if exiting_or_in_flight.is_none()
            && self.inner.execution_admission.has_in_flight_or_closed()
        {
            exiting_or_in_flight = Some("in_flight_admission");
        }
        if exiting_or_in_flight.is_none() && self.quiesce_resource_refresh().is_err() {
            exiting_or_in_flight = Some("resource_refresh_exit_pending");
        }

        if run_id.is_some()
            || turn_id.is_some()
            || !live_task_ids.is_empty()
            || exiting_or_in_flight.is_some()
        {
            Some(LiveExecutionSnapshot {
                run_id,
                turn_id,
                live_task_ids,
                exiting_or_in_flight,
            })
        } else {
            None
        }
    }

    /// Best-effort pre-fence abort of an active in-memory LLM run so `--force`
    /// can converge live turns without weakening the atomic admission gate.
    pub(crate) async fn abort_live_run_for_force_delete(&self) {
        let has_live_run = {
            let guard = self.inner.agent.lock().await;
            guard.current_run_abort.is_some() || guard.state.status == AgentStatus::AwakeRunning
        };
        if !has_live_run {
            return;
        }
        let _ = self
            .abort_current_run(crate::runtime::CurrentRunAbortRequest {
                run_id: None,
                mode: crate::runtime::CurrentRunAbortMode::StopAfterAbort,
            })
            .await;
        for _ in 0..40 {
            let settled = {
                let guard = self.inner.agent.lock().await;
                guard.current_run_abort.is_none()
                    && guard.state.status != AgentStatus::AwakeRunning
                    && !self.inner.execution_admission.has_in_flight_or_closed()
            };
            if settled {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// Atomically fence execution admission across all loaded affected runtimes
    /// while executing `admit`. Every acquired admission close is rolled back on
    /// error; only on `Ok` are all runtimes permanently closed and retired.
    pub(crate) async fn admit_force_delete_reserved_many<T, F>(
        runtimes: &[(String, RuntimeHandle)],
        admit: F,
    ) -> Result<T>
    where
        F: FnOnce(DeletionCommands) -> Result<T> + Send,
        T: Send,
    {
        admit_force_delete_recursive(runtimes, DeletionCommands::new(), admit).await
    }
}

fn admit_force_delete_recursive<'a, T, F>(
    runtimes: &'a [(String, RuntimeHandle)],
    mut commands: DeletionCommands,
    admit: F,
) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>
where
    F: FnOnce(DeletionCommands) -> Result<T> + Send + 'a,
    T: Send + 'a,
{
    Box::pin(async move {
        let Some(((agent_id, runtime), rest)) = runtimes.split_first() else {
            return admit(commands);
        };
        let _resources = runtime.quiesce_resource_refresh().map_err(|_| {
            anyhow::Error::new(LiveExecutionGateBlocked {
                agent_id: agent_id.clone(),
                snapshot: LiveExecutionSnapshot {
                    run_id: None,
                    turn_id: None,
                    live_task_ids: Vec::new(),
                    exiting_or_in_flight: Some("resource_refresh_exit_pending"),
                },
            })
        })?;
        let guard = runtime.inner.agent.lock().await;
        let tasks = runtime.inner.task_handles.lock().await;
        let shutdown = runtime
            .inner
            .shutdown_requested
            .load(std::sync::atomic::Ordering::SeqCst);
        let run_id = guard
            .current_run_abort
            .as_ref()
            .map(|abort| abort.run_id.clone())
            .or_else(|| guard.state.current_run_id.clone());
        let candidate =
            crate::runtime_db::deletion_admission::terminal_candidate(&guard.state).is_some();
        let turn_id = guard.state.current_turn_id.clone().filter(|_| !candidate);
        let mut live_task_ids = Vec::new();
        for (task, handle) in tasks.iter() {
            if let Some(command) = runtime.deletion_command(agent_id, task, handle) {
                commands.insert((agent_id.clone(), task.clone()), command);
            } else {
                live_task_ids.push(task.clone());
            }
        }
        live_task_ids.sort();
        let running_state = guard.state.status == AgentStatus::AwakeRunning
            || (!candidate && guard.state.current_execution_binding.is_some());
        if shutdown
            || run_id.is_some()
            || turn_id.is_some()
            || !live_task_ids.is_empty()
            || running_state
        {
            return Err(anyhow::Error::new(LiveExecutionGateBlocked {
                agent_id: agent_id.clone(),
                snapshot: LiveExecutionSnapshot {
                    run_id,
                    turn_id,
                    live_task_ids,
                    exiting_or_in_flight: shutdown
                        .then_some("runtime_exiting")
                        .or_else(|| running_state.then_some("live_execution")),
                },
            }));
        }
        let closing = runtime.inner.execution_admission.try_close().map_err(|_| {
            anyhow::Error::new(LiveExecutionGateBlocked {
                agent_id: agent_id.clone(),
                snapshot: LiveExecutionSnapshot {
                    run_id: None,
                    turn_id: None,
                    live_task_ids: Vec::new(),
                    exiting_or_in_flight: Some("in_flight_admission"),
                },
            })
        })?;
        drop(tasks);
        drop(guard);

        let result = admit_force_delete_recursive(rest, commands, admit).await?;
        closing.commit();
        runtime.close_mutation_admission();
        runtime
            .inner
            .shutdown_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        runtime.inner.notify.notify_one();
        Ok(result)
    })
}
