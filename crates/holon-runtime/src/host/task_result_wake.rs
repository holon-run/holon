use super::*;

/// Receipt after a committed result has durable wake work. The owner scan is
/// deliberately separate from the committing runtime: that runtime can retire
/// before its in-process notification runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskResultWakeTarget {
    pub(crate) agent_id: String,
    pub(crate) owner_key: String,
    pub(crate) record: crate::runtime_db::TaskResultSettlementRecord,
}

impl RuntimeHostBridge {
    pub(crate) fn notify_task_result_settlement(
        &self,
        target: &TaskResultWakeTarget,
    ) -> Option<bool> {
        let inner = self.inner.upgrade()?;
        if inner.runtime_recovery_token.is_cancelled() {
            return None;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(agent_id = %target.agent_id, "task-result wake has no host runtime");
            return None;
        };
        inner_task_result_wake_queue(&inner)
            .lock()
            .unwrap()
            .push_back(target.clone());
        let host = RuntimeHost { inner };
        handle.spawn(async move { host.drain_task_result_wakes().await }.with_current_subscriber());
        Some(true)
    }
}

fn inner_task_result_wake_queue(
    inner: &Arc<HostInner>,
) -> &std::sync::Mutex<std::collections::VecDeque<TaskResultWakeTarget>> {
    &inner.task_result_wakes
}

impl RuntimeHost {
    pub(super) fn ensure_task_result_wake_coordinator(&self) {
        if self
            .inner
            .task_result_wake_coordinator
            .lock()
            .unwrap()
            .is_some()
        {
            return;
        }
        let host = self.clone();
        let handle = tokio::spawn(
            async move { host.drain_task_result_wakes().await }.with_current_subscriber(),
        );
        *self.inner.task_result_wake_coordinator.lock().unwrap() = Some(handle);
    }

    pub(super) async fn shutdown_task_result_wake_coordinator(&self) {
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
            let next = self.inner.task_result_wakes.lock().unwrap().pop_front();
            let Some(target) = next else { return };
            if let Err(error) = self.reconcile_task_result_wake(&target).await {
                tracing::warn!(
                    agent_id = %target.agent_id,
                    task_id = %target.record.task_id,
                    result_identity = %target.record.result_identity,
                    error = %error,
                    "committed task-result wake remains durable for later recovery"
                );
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
