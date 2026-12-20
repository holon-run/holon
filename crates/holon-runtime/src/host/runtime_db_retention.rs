use super::*;

impl RuntimeHost {
    /// Serve transfers its pre-server lease so offline tools stay excluded
    /// until every admitted writer has drained and the Host is Closed.
    pub async fn adopt_runtime_db_maintenance_lease(
        &self,
        lease: crate::runtime_db::RuntimeDbLock,
    ) -> Result<()> {
        let registry = self.inner.runtimes.read().await;
        anyhow::ensure!(
            registry.phase == HostRuntimePhase::Open,
            "runtime admission closed"
        );
        anyhow::ensure!(
            lease.path() == self.config().runtime_db_maintenance_lock_path(),
            "runtime maintenance lease path mismatch"
        );
        let mut current = self
            .inner
            .runtime_db_maintenance_lock
            .lock()
            .expect("maintenance lease poisoned");
        anyhow::ensure!(
            current.is_none(),
            "runtime maintenance lease already installed"
        );
        *current = Some(lease);
        Ok(())
    }

    pub fn spawn_daemon_runtime_db_retention(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::debug!("daemon runtime db retention not spawned: no Tokio runtime");
            return;
        }
        if self.inner.daemon_retention_handle.lock().unwrap().is_some() {
            return;
        }
        if self
            .inner
            .runtime_db_maintenance_lock
            .lock()
            .unwrap()
            .is_none()
        {
            match crate::runtime_db::RuntimeDbLock::try_lock(
                self.config().runtime_db_maintenance_lock_path(),
            ) {
                Ok(lock) => {
                    *self.inner.runtime_db_maintenance_lock.lock().unwrap() = Some(lock);
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "daemon runtime db retention disabled: maintenance lock unavailable"
                    );
                    return;
                }
            }
        }
        let host = self.clone();
        let handle = tokio::spawn(async move {
            host.run_daemon_runtime_db_retention().await;
        });
        *self.inner.daemon_retention_handle.lock().unwrap() = Some(handle);
    }

    pub async fn shutdown_daemon_runtime_db_retention(&self) {
        self.inner.daemon_retention_token.cancel();
        let handle = self.inner.daemon_retention_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        // The lease fences all serve writers through Host shutdown, including
        // runtime and cold mutation drains after retention has stopped.
    }

    /// Cadence for best-effort WAL truncation on the maintenance daemon.
    /// Bounds the wal-index high-water mark between autocheckpoint rounds
    /// without blocking foreground readers or writers.
    const RUNTIME_DB_WAL_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(15 * 60);

    /// Short catch-up backoff between bounded retention batches while an
    /// enabled policy still has remaining expired backlog to drain.
    const RUNTIME_DB_RETENTION_CATCHUP_INTERVAL: Duration = Duration::from_secs(5);

    /// Maximum consecutive zero-delete cursor-advance catch-up passes before
    /// falling back to `interval_hours`, preventing a permanently protected
    /// prefix from waking every few seconds indefinitely.
    const MAX_ZERO_DELETE_CATCHUP_PASSES: u32 = 16;

    async fn run_daemon_runtime_db_retention(self) {
        let mut next_wal_checkpoint = tokio::time::Instant::now();
        // Retention keeps its own deadline so the shorter WAL checkpoint
        // cadence cannot silently raise the retention pass frequency above
        // the configured interval.
        let mut next_retention_pass = tokio::time::Instant::now();
        let mut zero_delete_catchup_passes = 0_u32;
        loop {
            if self.inner.daemon_retention_token.is_cancelled() {
                break;
            }
            let now = tokio::time::Instant::now();
            if now >= next_wal_checkpoint {
                next_wal_checkpoint = now + Self::RUNTIME_DB_WAL_CHECKPOINT_INTERVAL;
                self.run_runtime_db_wal_checkpoint().await;
                self.drain_pending_artifact_deletions().await;
            }
            let policy = match self.config().runtime_db_retention_policy() {
                Ok(policy) => policy,
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "daemon runtime db retention: invalid reloaded policy"
                    );
                    if self
                        .wait_daemon_retention_round(Duration::from_secs(60))
                        .await
                    {
                        break;
                    }
                    continue;
                }
            };
            let retention_enabled = policy.enabled;
            let retention_round =
                Duration::from_secs(policy.interval_hours.saturating_mul(60 * 60));
            if retention_enabled && now >= next_retention_pass {
                next_retention_pass = now + retention_round;
                let result = self
                    .run_scoped_retention_pass(policy, chrono::Utc::now())
                    .await;
                match result {
                    Ok(report) => {
                        let catchup = if report.has_more_backlog() {
                            if report.made_progress() {
                                zero_delete_catchup_passes = 0;
                                true
                            } else if zero_delete_catchup_passes
                                < Self::MAX_ZERO_DELETE_CATCHUP_PASSES
                            {
                                zero_delete_catchup_passes += 1;
                                true
                            } else {
                                zero_delete_catchup_passes = 0;
                                false
                            }
                        } else {
                            zero_delete_catchup_passes = 0;
                            false
                        };
                        if catchup {
                            next_retention_pass = tokio::time::Instant::now()
                                + Self::RUNTIME_DB_RETENTION_CATCHUP_INTERVAL.min(retention_round);
                        }
                        tracing::info!(
                            audit_deleted = report.audit_events.deleted_rows,
                            transcript_deleted = report.transcript_entries.deleted_rows,
                            tool_deleted = report.tool_executions.deleted_rows,
                            usage_deleted = report.usage_attempts.deleted_rows,
                            receipt_deleted = report.input_mutation_receipts.deleted_rows,
                            source_revision_deleted =
                                report.conversation_source_revisions.deleted_rows,
                            model_request_deleted = report.model_requests.deleted_rows,
                            queue_deleted = report.queue_entries.deleted_rows,
                            catchup_scheduled = catchup,
                            elapsed_ms = report.elapsed_ms,
                            freelist_pages = report.freelist_pages_after,
                            "daemon runtime db retention pass completed"
                        );
                    }
                    Err(error) => {
                        zero_delete_catchup_passes = 0;
                        tracing::warn!(
                            error = %error,
                            "daemon runtime db retention pass failed"
                        );
                    }
                }
            }
            // Sleep until the earlier pending deadline. While retention is
            // disabled its deadline stays in the past and must not shrink the
            // wait; policy reloads are still observed on every checkpoint wake.
            let now = tokio::time::Instant::now();
            let mut wait = next_wal_checkpoint.saturating_duration_since(now);
            if retention_enabled {
                wait = wait.min(next_retention_pass.saturating_duration_since(now));
            }
            if self.wait_daemon_retention_round(wait).await {
                break;
            }
        }
    }

    /// Drains queued turn-artifact deletions: each committed row unlinks one
    /// managed file under the owning agent's home and then removes its queue
    /// row. Reads are fenced from commit time (not unlink time), so failures
    /// only delay disk reclaim, never content visibility. See
    /// docs/rfcs/conversation-turn-deletion.md §6.
    pub(crate) async fn drain_pending_artifact_deletions(&self) {
        let db = self.inner.runtime_db.clone();
        let pending = match tokio::task::spawn_blocking({
            let db = db.clone();
            move || crate::runtime_db::turn_content_deletion::pending_artifact_deletions(&db)
        })
        .await
        {
            Ok(Ok(pending)) => pending,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "pending artifact deletion listing failed");
                return;
            }
            Err(error) => {
                tracing::warn!(error = %error, "pending artifact deletion worker panicked");
                return;
            }
        };
        for item in pending {
            self.unlink_pending_artifact(&item).await;
        }
    }

    pub(super) async fn unlink_pending_artifact(
        &self,
        item: &crate::runtime_db::turn_content_deletion::PendingArtifactDeletion,
    ) {
        use crate::runtime_db::turn_content_deletion::{
            pending_artifact_unlink_is_current, remove_pending_artifact_deletion,
        };
        // Admission, Archive, Home and Finalize share this fence. Revalidate
        // a previously listed item before resolving its home or unlinking.
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        let db = self.runtime_db();
        match pending_artifact_unlink_is_current(db, item) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(
                    agent_id = %item.agent_id,
                    error = %error,
                    "pending artifact deletion ownership check failed; will retry"
                );
                return;
            }
        }
        let home = match self.agent_storage(&item.agent_id) {
            Ok(storage) => storage.data_dir().to_path_buf(),
            Err(error) => {
                tracing::warn!(
                    agent_id = %item.agent_id,
                    error = %error,
                    "pending artifact deletion skipped: agent storage unavailable"
                );
                return;
            }
        };
        // Paths are evidence, not authority: only managed prefixes under
        // the agent home qualify and traversal/symlinks escaping home are rejected.
        const DRAIN_MANAGED_PREFIXES: [&str; 4] = [
            "tool-artifacts/",
            "media/inbox/",
            "media/generated/",
            "task-output/",
        ];
        if item.relative_path.contains("..")
            || item.relative_path.contains('\0')
            || item.relative_path.contains('\\')
            || std::path::Path::new(&item.relative_path).is_absolute()
            || !DRAIN_MANAGED_PREFIXES
                .iter()
                .any(|prefix| item.relative_path.starts_with(prefix))
        {
            tracing::warn!(
                agent_id = %item.agent_id,
                relative_path = %item.relative_path,
                "pending artifact deletion rejected: path is outside managed prefixes or escapes the agent home"
            );
            return;
        }
        let target = home.join(&item.relative_path);
        let outcome = match std::fs::symlink_metadata(&target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    tracing::warn!(
                        agent_id = %item.agent_id,
                        relative_path = %item.relative_path,
                        "pending artifact deletion rejected: target is not a regular file"
                    );
                    return;
                }
                match (std::fs::canonicalize(&home), std::fs::canonicalize(&target)) {
                    (Ok(canonical_home), Ok(canonical_target))
                        if canonical_target.starts_with(&canonical_home) =>
                    {
                        std::fs::remove_file(&canonical_target)
                    }
                    (Ok(_), Ok(_)) => {
                        tracing::warn!(
                            agent_id = %item.agent_id,
                            relative_path = %item.relative_path,
                            "pending artifact deletion rejected: canonical target escapes agent home"
                        );
                        return;
                    }
                    (Err(error), _) | (_, Err(error)) => Err(error),
                }
            }
        };
        match outcome {
            Ok(()) => {
                if let Err(error) =
                    remove_pending_artifact_deletion(db, &item.agent_id, &item.relative_path)
                {
                    tracing::warn!(
                        agent_id = %item.agent_id,
                        relative_path = %item.relative_path,
                        error = %error,
                        "pending artifact deletion row removal failed; will retry"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    agent_id = %item.agent_id,
                    relative_path = %item.relative_path,
                    error = %error,
                    "pending artifact deletion unlink failed; will retry"
                );
            }
        }
    }

    /// Best-effort WAL truncation on the maintenance daemon's schedule. This
    /// daemon holds the fleet-wide maintenance lock, so exactly one process
    /// checkpoints; a busy database retries on the next round.
    async fn run_runtime_db_wal_checkpoint(&self) {
        let db = self.inner.runtime_db.clone();
        let result = tokio::task::spawn_blocking(move || db.run_wal_checkpoint_pass()).await;
        match result {
            Ok(Ok(report)) => {
                crate::diagnostics::record_runtime_db_wal_checkpoint(&report);
                if report.busy {
                    tracing::debug!(
                        wal_bytes = report.wal_bytes_before,
                        active_reader_leases = report.active_reader_leases,
                        oldest_active_reader_lease_ms = report.oldest_active_reader_lease_ms,
                        "runtime db wal checkpoint deferred: database busy"
                    );
                } else {
                    tracing::info!(
                        wal_bytes_before = report.wal_bytes_before,
                        wal_bytes_after = report.wal_bytes_after,
                        log_frames = report.log_frames,
                        checkpointed_frames = report.checkpointed_frames,
                        active_reader_leases = report.active_reader_leases,
                        oldest_active_reader_lease_ms = report.oldest_active_reader_lease_ms,
                        elapsed_ms = report.elapsed_ms,
                        "runtime db wal checkpoint pass completed"
                    );
                }
            }
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "runtime db wal checkpoint pass failed");
            }
            Err(error) => {
                tracing::warn!(error = %error, "runtime db wal checkpoint task failed");
            }
        }
    }

    async fn wait_daemon_retention_round(&self, duration: Duration) -> bool {
        tokio::select! {
            _ = self.inner.daemon_retention_token.cancelled() => true,
            _ = tokio::time::sleep(duration) => false,
        }
    }
}
