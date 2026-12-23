use super::*;

/// Receipt after a committed result has durable wake work. The owner scan is
/// deliberately separate from the committing runtime: that runtime can retire
/// before its in-process notification runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskResultWakeTarget {
    pub(crate) agent_id: String,
    pub(crate) record: crate::runtime_db::TaskResultSettlementRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskResultWakeNotification {
    Queued,
    HostUnavailable,
    HostClosing,
    RuntimeUnavailable,
}

impl RuntimeHostBridge {
    pub(crate) fn notify_task_result_settlement(
        &self,
        target: &TaskResultWakeTarget,
    ) -> TaskResultWakeNotification {
        let Some(inner) = self.inner.upgrade() else {
            return TaskResultWakeNotification::HostUnavailable;
        };
        if inner.task_result_wake_token.is_cancelled() {
            return TaskResultWakeNotification::HostClosing;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(agent_id = %target.agent_id, "task-result wake has no host runtime");
            return TaskResultWakeNotification::RuntimeUnavailable;
        };
        inner
            .task_result_wakes
            .lock()
            .unwrap()
            .push_back(target.clone());
        let host = RuntimeHost { inner };
        host.ensure_task_result_wake_coordinator(&handle);
        host.inner.task_result_wake_notify.notify_one();
        TaskResultWakeNotification::Queued
    }
}

impl RuntimeHost {
    pub(super) fn ensure_task_result_wake_coordinator(&self, handle: &tokio::runtime::Handle) {
        let mut coordinator = self.inner.task_result_wake_coordinator.lock().unwrap();
        if coordinator.is_some() {
            return;
        }
        if self.inner.task_result_wake_token.is_cancelled() {
            return;
        }
        let host = self.clone();
        let task = handle
            .spawn(async move { host.drain_task_result_wakes().await }.with_current_subscriber());
        *coordinator = Some(task);
    }

    pub(super) async fn shutdown_task_result_wake_coordinator(&self) {
        self.inner.task_result_wake_token.cancel();
        self.inner.task_result_wake_notify.notify_one();
        let handle = self
            .inner
            .task_result_wake_coordinator
            .lock()
            .unwrap()
            .take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
    }

    async fn drain_task_result_wakes(self) {
        loop {
            tokio::select! {
                _ = self.inner.task_result_wake_token.cancelled() => return,
                _ = self.inner.task_result_wake_notify.notified() => {}
            }
            loop {
                let next = { self.inner.task_result_wakes.lock().unwrap().pop_front() };
                let Some(target) = next else {
                    break;
                };
                if let Err(error) = self.reconcile_task_result_wake(&target).await {
                    tracing::warn!(
                        agent_id = %target.agent_id,
                        task_id = %target.record.task_id,
                        result_identity = %target.record.result_identity,
                        error = %error,
                        "committed task-result wake remains durable for later recovery; retrying"
                    );
                    self.inner
                        .task_result_wakes
                        .lock()
                        .unwrap()
                        .push_back(target);
                    tokio::select! {
                        _ = self.inner.task_result_wake_token.cancelled() => return,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
                    }
                }
            }
        }
    }

    async fn reconcile_task_result_wake(
        &self,
        target: &TaskResultWakeTarget,
    ) -> anyhow::Result<()> {
        let runtime = self
            .activate_agent(&target.agent_id, RuntimeActivationReason::Wake)
            .await?;
        runtime.emit_due_task_result_recovery().await?;
        Ok(())
    }
}
