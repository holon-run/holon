use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use holon_inbox::InboxStore;
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::config::InboxRetention;

#[derive(Default)]
pub(super) struct InboxPruner {
    stop: CancellationToken,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
#[path = "inbox_prune_tests.rs"]
mod tests;

impl InboxPruner {
    pub(super) fn start(
        &self,
        inbox: &Arc<AsyncMutex<Option<InboxStore>>>,
        retention: InboxRetention,
        now: impl Fn() -> DateTime<Utc> + Send + 'static,
    ) -> Result<()> {
        let Some(interval) = retention.interval else {
            return Ok(());
        };
        let mut worker = self.worker.lock().unwrap();
        if worker.is_some() || self.stop.is_cancelled() {
            return Ok(());
        }
        let mut deadline = Instant::now()
            .checked_add(interval)
            .context("runtime.inbox_prune_interval_secs is out of range for the daemon timer")?;
        let inbox = Arc::clone(inbox);
        let stop = self.stop.clone();
        *worker = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => return,
                    _ = tokio::time::sleep_until(deadline) => {},
                };
                let mut inbox = tokio::select! {
                    biased;
                    _ = stop.cancelled() => return,
                    inbox = Arc::clone(&inbox).lock_owned() => inbox,
                };
                let at = now();
                let result = tokio::task::spawn_blocking(move || {
                    inbox
                        .as_mut()
                        .expect("inbox pruner starts after mount")
                        .prune_retained(at, retention.acked)
                })
                .await;
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) => {
                        tracing::warn!("daemon inbox retention prune failed; will retry next cycle")
                    }
                    Err(_) => tracing::warn!(
                        "daemon inbox retention worker failed; will retry next cycle"
                    ),
                }
                // Await this write before scheduling another. Neither downtime
                // nor a delayed write generates a burst of missed invocations.
                let Some(next) = Instant::now().checked_add(interval) else {
                    tracing::warn!("daemon inbox retention timer deadline out of range");
                    return;
                };
                deadline = next;
            }
        }));
        Ok(())
    }

    pub(super) async fn stop(&self) {
        let worker = {
            let mut worker = self.worker.lock().unwrap();
            self.stop.cancel();
            worker.take()
        };
        if let Some(worker) = worker {
            let _ = worker.await;
        }
    }
}

impl Drop for InboxPruner {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
