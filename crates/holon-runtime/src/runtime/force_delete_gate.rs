//! Read-only live-execution inspection and atomic admission fencing for
//! control-plane force delete (#5575).
//!
//! Unlike safe cleanup (`admit_idle_cleanup_reserved`), force delete permits
//! queued inputs, sleeping deadlines, timers, and pending wakes — while strictly
//! refusing any live running turn, live command task, or in-flight execution
//! admission. On rejection, every acquired `ClosedAdmission` guard drops without
//! committing so no partial fencing occurs.

use super::*;
use std::future::Future;
use std::pin::Pin;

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
    /// Pure read-only inspection of live in-memory execution state on a loaded
    /// runtime. Never wakes, quiesces, closes admission, or mutates state.
    pub(crate) async fn peek_force_delete_live_execution(&self) -> Option<LiveExecutionSnapshot> {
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
            if let Some(id) = &guard.state.current_turn_id {
                turn_id = Some(id.clone());
            }
            if guard.state.status == AgentStatus::AwakeRunning
                || guard.state.current_execution_binding.is_some()
            {
                if run_id.is_none() && turn_id.is_none() && exiting_or_in_flight.is_none() {
                    exiting_or_in_flight = Some("live_execution");
                }
            }
            let mut ids: Vec<String> = tasks.keys().cloned().collect();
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

    /// Atomically fence execution admission across all loaded affected runtimes
    /// while executing `admit`. Every acquired admission close is rolled back on
    /// error; only on `Ok` are all runtimes permanently closed and retired.
    pub(crate) async fn admit_force_delete_reserved_many<T, F>(
        runtimes: &[(String, RuntimeHandle)],
        admit: F,
    ) -> Result<T>
    where
        F: FnOnce() -> Result<T> + Send,
        T: Send,
    {
        admit_force_delete_recursive(runtimes, admit).await
    }
}

fn admit_force_delete_recursive<'a, T, F>(
    runtimes: &'a [(String, RuntimeHandle)],
    admit: F,
) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>
where
    F: FnOnce() -> Result<T> + Send + 'a,
    T: Send + 'a,
{
    Box::pin(async move {
        let Some(((agent_id, runtime), rest)) = runtimes.split_first() else {
            return admit();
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
        let turn_id = guard.state.current_turn_id.clone();
        let mut live_task_ids: Vec<String> = tasks.keys().cloned().collect();
        live_task_ids.sort();
        let running_state = guard.state.status == AgentStatus::AwakeRunning
            || guard.state.current_execution_binding.is_some();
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

        let result = admit_force_delete_recursive(rest, admit).await?;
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
