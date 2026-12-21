//! Physical original-loop exit; never a durable State or terminal ACK.
use super::*;

pub(crate) struct JoinedRuntimeLoopExit {
    process_registry_id: uuid::Uuid,
    owner_epoch: u64,
    incarnation: u64,
}
impl JoinedRuntimeLoopExit {
    // Only Host collectors supply the original registered runtime/monitor pair.
    pub(super) fn from_finished_monitor(
        runtime: &RuntimeHandle,
        original: &tokio::task::AbortHandle,
    ) -> Result<Self> {
        anyhow::ensure!(
            !runtime.accepts_execution_admission(),
            "loop exit requires closed execution admission"
        );
        anyhow::ensure!(
            runtime.matches_original_loop_monitor(original),
            "runtime loop exit has another original monitor"
        );
        anyhow::ensure!(
            original.is_finished(),
            "original runtime loop has not exited"
        );
        Ok(Self {
            process_registry_id: runtime.original_process_registry_id(),
            owner_epoch: runtime.instance_owner_epoch(),
            incarnation: runtime.instance_incarnation(),
        })
    }
    pub(crate) fn matches(&self, runtime: &RuntimeHandle) -> bool {
        self.process_registry_id == runtime.original_process_registry_id()
            && self.owner_epoch == runtime.instance_owner_epoch()
            && self.incarnation == runtime.instance_incarnation()
            && !runtime.accepts_execution_admission()
    }
}
impl RuntimeHost {
    pub(super) async fn acknowledge_registered_loop_exit(
        &self,
        runtime: &RuntimeHandle,
        original: &tokio::task::AbortHandle,
    ) -> Result<()> {
        anyhow::ensure!(
            !runtime.accepts_execution_admission(),
            "original loop admission is still open"
        );
        anyhow::ensure!(
            runtime.matches_original_loop_monitor(original),
            "runtime retirement has another original monitor"
        );
        // A phase channel can close during Future drop, just before Tokio marks
        // the original monitor finished. Observe actual exit, not that hint.
        tokio::time::timeout(HOST_SHUTDOWN_GRACE, async {
            while !original.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("original runtime loop exit has not completed")?;
        let exit = JoinedRuntimeLoopExit::from_finished_monitor(runtime, original)?;
        runtime.acknowledge_joined_runtime_loop_exit(&exit).await
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
