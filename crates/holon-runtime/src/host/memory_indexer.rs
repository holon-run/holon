use super::*;

impl RuntimeHost {
    /// Storage handle for the daemon-shared memory index.
    ///
    /// The shared index lives at the host level, so any agent-scoped storage
    /// resolves to the same path. Prefer the resolved default agent, but fall
    /// back to host-scoped storage when no default agent exists yet instead of
    /// materializing a phantom `<data_dir>/agents/<fallback>` directory
    /// (issue #3445).
    fn default_shared_index_storage(&self) -> Result<AppStorage> {
        match self.configured_default_agent_id()? {
            Some(agent_id) => self.agent_storage(&agent_id),
            None => Ok(self.inner.registry.host_storage()),
        }
    }

    /// Spawn a single daemon-level memory indexer that covers all agents.
    ///
    /// Replaces the previous per-`RuntimeHandle` indexer model where every
    /// agent spawned its own indexer polling the shared runtime DB.  The
    /// daemon indexer discovers work precisely via
    /// `agent_ids_with_pending()`, processes each agent's outbox, and waits
    /// on a shared `Notify` driven by evidence writes.
    pub fn spawn_daemon_memory_indexer(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::debug!("daemon memory indexer not spawned: no Tokio runtime");
            return;
        }
        let host = self.clone();
        let handle = tokio::spawn(async move {
            host.run_daemon_memory_indexer().await;
        });
        *self.inner.daemon_indexer_handle.lock().unwrap() = Some(handle);
    }

    /// Signal the daemon memory indexer to stop and await its exit.
    ///
    /// Called during graceful shutdown so the indexer does not outlive the
    /// process servers.
    pub async fn shutdown_daemon_memory_indexer(&self) {
        self.inner.daemon_indexer_token.cancel();
        let handle = self.inner.daemon_indexer_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Keep background slices small enough to yield before the watchdog even
    /// when source projection must scan a large runtime database.
    const DAEMON_INDEXER_BATCH: usize = 50;
    const DAEMON_INDEXER_FALLBACK_POLL: Duration = Duration::from_secs(60);
    /// First retry delay for a failing memory-index agent before exponential
    /// growth.
    const MEMORY_INDEXER_RETRY_BASE: Duration = Duration::from_millis(500);
    /// Upper bound for a failing agent's retry delay.
    const MEMORY_INDEXER_RETRY_MAX: Duration = Duration::from_secs(30);
    /// Minimum spacing between daemon indexer slices that did work. A large
    /// self-heal set must yield between agents, not only after the whole set.
    const MEMORY_INDEXER_MIN_WORK_GAP: Duration = Duration::from_millis(500);
    /// A bounded slice should normally finish well below this threshold.
    /// Warn while the blocking task is still running so a slow source read or
    /// SQLite stall is observable instead of only being reported after return.
    const MEMORY_INDEXER_AGENT_WATCHDOG: Duration = Duration::from_secs(30);
    /// After this many consecutive refresh failures for one agent, request a
    /// full rebuild so a stuck outbox prefix can be acknowledged through the
    /// produced watermark and the agent's debt settles instead of retrying
    /// the same head row forever.
    pub(super) const MEMORY_INDEXER_REBUILD_AFTER_FAILED_ATTEMPTS: u32 = 6;

    async fn run_daemon_memory_indexer(self) {
        use crate::memory::{
            memory_index_agent_ids_needing_backfill, memory_index_agent_ids_with_pending,
            refresh_memory_index_bounded,
        };
        // Process-local per-agent retry backoff. A persistently failing agent
        // (for example a locked index) must not be retried on every global
        // notify driven by other agents' writes.
        let mut agent_retry_not_before: HashMap<String, (tokio::time::Instant, u32)> =
            HashMap::new();
        let mut next_markdown_scan = tokio::time::Instant::now();
        loop {
            if self.inner.daemon_indexer_token.is_cancelled() {
                break;
            }
            let runtime_agent_ids = match self
                .inner
                .runtime_db
                .runtime_index_outbox()
                .agent_ids_with_pending_async()
                .await
            {
                Ok(ids) => ids,
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to query pending agents");
                    self.wait_daemon_indexer_round(None).await;
                    continue;
                }
            };
            let default_storage = match self.default_shared_index_storage() {
                Ok(storage) => storage,
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to open shared index");
                    self.wait_daemon_indexer_round(None).await;
                    continue;
                }
            };
            let pending_source_agent_ids = match memory_index_agent_ids_with_pending(
                &default_storage,
            ) {
                Ok(ids) => ids.into_iter().collect::<std::collections::BTreeSet<_>>(),
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to query pending source agents");
                    self.wait_daemon_indexer_round(None).await;
                    continue;
                }
            };
            // Self-heal discovery: agents whose only outstanding work is a
            // dirty marker or missing full-backfill checkpoints never appear
            // in the pending-row enumerations above. Without this union they
            // stay freshness=stale forever (issue #2895).
            let host = self.clone();
            let mut backfill_candidates: Vec<String> = match spawn_blocking(move || {
                let axes = host
                    .runtime_db()
                    .agent_canonical_relations()
                    .active_attachment_and_durability_map()?;
                let mut candidates = Vec::new();
                for record in host.agent_identity_records()? {
                    let (attachment, durability) =
                        axes.get(&record.agent_id).copied().unwrap_or((None, None));
                    if record.status == AgentRegistryStatus::Active
                        && crate::host::is_persistent_independent_from_axes(
                            &record, attachment, durability,
                        )
                    {
                        candidates.push(record.agent_id);
                    }
                }
                Ok::<_, anyhow::Error>(candidates)
            })
            .await
            {
                Ok(Ok(ids)) => ids,
                Ok(Err(error)) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to query agent identities");
                    Vec::new()
                }
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: identity worker failed");
                    self.wait_daemon_indexer_round(None).await;
                    continue;
                }
            };
            match self
                .inner
                .runtime_db
                .runtime_index_outbox()
                .agent_ids_with_watermarks_async()
                .await
            {
                Ok(ids) => backfill_candidates.extend(ids),
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to query watermark agents");
                }
            }
            let self_heal_agent_ids = match memory_index_agent_ids_needing_backfill(
                &default_storage,
                &backfill_candidates,
            ) {
                Ok(ids) => ids.into_iter().collect::<std::collections::BTreeSet<_>>(),
                Err(error) => {
                    tracing::warn!(error = %error, "daemon memory indexer: failed to query self-heal agents");
                    self.wait_daemon_indexer_round(None).await;
                    continue;
                }
            };
            // External file writes produce neither an outbox row nor a notification.
            // Reconcile on the fallback cadence, not on every unrelated runtime write.
            let now = tokio::time::Instant::now();
            let scan_markdown = now >= next_markdown_scan;
            if scan_markdown {
                next_markdown_scan = now + Self::DAEMON_INDEXER_FALLBACK_POLL;
            }
            let agent_ids = runtime_agent_ids
                .into_iter()
                .chain(pending_source_agent_ids.iter().cloned())
                .chain(self_heal_agent_ids.iter().cloned())
                .chain(backfill_candidates.into_iter().filter(|_| scan_markdown))
                .collect::<std::collections::BTreeSet<_>>();

            let mut did_work = false;
            for agent_id in &agent_ids {
                if let Some((not_before, _)) = agent_retry_not_before.get(agent_id) {
                    if tokio::time::Instant::now() < *not_before {
                        continue;
                    }
                }
                let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
                let _bootstrap_guard = bootstrap_lock.lock().await;
                let host = self.clone();
                let read_agent_id = agent_id.clone();
                let status =
                    spawn_blocking(move || host.memory_indexer_agent_status(&read_agent_id))
                        .await
                        .unwrap_or_else(|error| Err(error.into()));
                match status {
                    Ok(Some(AgentRegistryStatus::Active)) => {}
                    Ok(Some(status)) => {
                        agent_retry_not_before.remove(agent_id);
                        tracing::debug!(
                            agent_id = %agent_id,
                            status = ?status,
                            "daemon memory indexer: skipped non-active identity"
                        );
                        continue;
                    }
                    Ok(None) => {
                        agent_retry_not_before.remove(agent_id);
                        tracing::warn!(
                            agent_id = %agent_id,
                            "daemon memory indexer: skipped unknown identity"
                        );
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(
                            agent_id = %agent_id,
                            error = %error,
                            "daemon memory indexer: failed closed while reading identity"
                        );
                        continue;
                    }
                }
                let storage = match self.agent_storage(agent_id) {
                    Ok(storage) => storage,
                    Err(error) => {
                        tracing::warn!(
                            agent_id = %agent_id,
                            error = %error,
                            "daemon memory indexer: failed to open storage"
                        );
                        continue;
                    }
                };
                let needs_self_heal = self_heal_agent_ids.contains(agent_id);
                let self_heal_agent_id = agent_id.clone();
                let mut refresh_task = crate::runtime::join_once::JoinOnce::new(
                    tokio::task::spawn_blocking(move || {
                        if needs_self_heal {
                            // Make the rebuild durable: the pending intent row
                            // survives daemon restarts and keeps the agent in the
                            // pending enumeration until the rebuild lands.
                            if let Err(error) = crate::memory::request_memory_index_rebuild(
                                &storage,
                                None,
                                "self_heal",
                            ) {
                                tracing::warn!(
                                    agent_id = %self_heal_agent_id,
                                    error = %error,
                                    "daemon memory indexer: failed to enqueue self-heal rebuild intent"
                                );
                                // Keep refreshing: the outbox/pending drain still
                                // applies, and discovery retries the intent.
                            }
                        }
                        refresh_memory_index_bounded(&storage, None, Self::DAEMON_INDEXER_BATCH)
                    }),
                );
                let watchdog = tokio::time::sleep(Self::MEMORY_INDEXER_AGENT_WATCHDOG);
                tokio::pin!(watchdog);
                let result = tokio::select! {
                    result = &mut refresh_task => result,
                    () = &mut watchdog => {
                        tracing::warn!(
                            agent_id = %agent_id,
                            threshold_ms = Self::MEMORY_INDEXER_AGENT_WATCHDOG.as_millis() as u64,
                            "daemon memory indexer: agent refresh exceeded watchdog threshold"
                        );
                        refresh_task.await
                    }
                };
                match result {
                    Ok(Ok(status)) => {
                        agent_retry_not_before.remove(agent_id);
                        let agent_did_work = status.lag > 0
                            || status.consumption_was_limited
                            || status.rebuild_phase.is_some()
                            // A successful rebuild consumes every pending source
                            // for the agent, so another immediate round is useful.
                            || (pending_source_agent_ids.contains(agent_id)
                                && status.skipped_error_count == 0);
                        did_work |= agent_did_work;
                        tracing::debug!(
                            agent_id = %agent_id,
                            freshness = %status.freshness,
                            lag = status.lag,
                            rebuild_phase = status.rebuild_phase.as_deref(),
                            rebuild_documents_processed = status.rebuild_documents_processed,
                            rebuild_last_progress_at = ?status.rebuild_last_progress_at,
                            "daemon memory indexer: processed agent"
                        );
                        if agent_did_work && self.wait_daemon_indexer_work_gap().await {
                            return;
                        }
                    }
                    Ok(Err(error)) => {
                        let attempts = agent_retry_not_before
                            .get(agent_id)
                            .map(|(_, attempts)| *attempts)
                            .unwrap_or(0);
                        let delay = Self::memory_indexer_retry_delay(attempts);
                        tracing::warn!(
                            agent_id = %agent_id,
                            retry_in_ms = delay.as_millis() as u64,
                            error = ?error,
                            "daemon memory indexer: refresh failed; backing off agent"
                        );
                        Self::back_off_memory_indexer_agent(&mut agent_retry_not_before, agent_id);
                        self.quarantine_repeatedly_failing_agent(agent_id, attempts + 1)
                            .await;
                    }
                    Err(error) => {
                        let attempts = agent_retry_not_before
                            .get(agent_id)
                            .map(|(_, attempts)| *attempts)
                            .unwrap_or(0);
                        let delay = Self::memory_indexer_retry_delay(attempts);
                        tracing::warn!(
                            agent_id = %agent_id,
                            retry_in_ms = delay.as_millis() as u64,
                            error = ?error,
                            "daemon memory indexer: task failed; backing off agent"
                        );
                        Self::back_off_memory_indexer_agent(&mut agent_retry_not_before, agent_id);
                        self.quarantine_repeatedly_failing_agent(agent_id, attempts + 1)
                            .await;
                    }
                }
            }

            if !did_work {
                let next_retry_at = agent_retry_not_before
                    .values()
                    .map(|(not_before, _)| *not_before)
                    .min();
                self.wait_daemon_indexer_round(next_retry_at).await;
            }
        }
    }

    pub(super) fn memory_indexer_agent_status(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentRegistryStatus>> {
        Ok(self
            .runtime_db()
            .agent_identities()
            .latest(agent_id)?
            .map(|identity| identity.status))
    }

    /// Exponential retry delay with a cap and ±25% jitter so concurrent
    /// failing agents do not retry in lockstep.
    pub(super) fn memory_indexer_retry_delay(attempts: u32) -> Duration {
        let shift = attempts.min(8);
        let exponential = Self::MEMORY_INDEXER_RETRY_BASE
            .saturating_mul(1u32.checked_shl(shift).unwrap_or(u32::MAX));
        let capped = exponential.min(Self::MEMORY_INDEXER_RETRY_MAX);
        let jitter_unit = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos() % 1000)
            .unwrap_or(0) as f64;
        let factor = 0.75 + jitter_unit / 2000.0;
        Duration::from_secs_f64(capped.as_secs_f64() * factor)
    }

    fn back_off_memory_indexer_agent(
        agent_retry_not_before: &mut HashMap<String, (tokio::time::Instant, u32)>,
        agent_id: &str,
    ) {
        let attempts = agent_retry_not_before
            .get(agent_id)
            .map(|(_, attempts)| *attempts)
            .unwrap_or(0);
        let delay = Self::memory_indexer_retry_delay(attempts);
        agent_retry_not_before.insert(
            agent_id.to_string(),
            (tokio::time::Instant::now() + delay, attempts + 1),
        );
    }

    /// An agent whose refresh keeps failing at the same outbox head row can
    /// never settle: head-of-line blocking freezes its cursor forever
    /// (issue #2939). Whenever the backoff attempt counter reaches a
    /// multiple of `MEMORY_INDEXER_REBUILD_AFTER_FAILED_ATTEMPTS`, request a
    /// full rebuild: the rebuild re-collects canonical sources and
    /// acknowledges the outbox through the produced watermark, which clears
    /// the stuck prefix instead of retrying it indefinitely.
    async fn quarantine_repeatedly_failing_agent(&self, agent_id: &str, attempts_after: u32) {
        if !Self::memory_indexer_should_request_rebuild(attempts_after) {
            return;
        }
        let storage = match self.agent_storage(agent_id) {
            Ok(storage) => storage,
            Err(error) => {
                tracing::warn!(
                    agent_id = %agent_id,
                    error = %error,
                    "daemon memory indexer: failed to open storage for failure rebuild"
                );
                return;
            }
        };
        let result = tokio::task::spawn_blocking(move || {
            crate::memory::request_memory_index_rebuild(&storage, None, "repeated_refresh_failure")
        })
        .await;
        match result {
            Ok(Ok(())) => tracing::info!(
                agent_id = %agent_id,
                attempts = attempts_after,
                "daemon memory indexer: scheduled rebuild for repeatedly failing agent"
            ),
            Ok(Err(error)) => tracing::warn!(
                agent_id = %agent_id,
                error = ?error,
                "daemon memory indexer: failed to schedule failure rebuild"
            ),
            Err(error) => tracing::warn!(
                agent_id = %agent_id,
                error = ?error,
                "daemon memory indexer: failure rebuild task join failed"
            ),
        }
    }

    /// Rebuild requests fire when the attempt count first reaches the
    /// threshold and on every threshold-sized multiple afterwards, so a
    /// rebuild that itself fails is re-requested on later backoff rounds.
    pub(super) fn memory_indexer_should_request_rebuild(attempts_after: u32) -> bool {
        let threshold = Self::MEMORY_INDEXER_REBUILD_AFTER_FAILED_ATTEMPTS;
        attempts_after >= threshold && attempts_after.is_multiple_of(threshold)
    }

    pub(super) async fn wait_daemon_indexer_work_gap(&self) -> bool {
        tokio::select! {
            _ = self.inner.daemon_indexer_token.cancelled() => true,
            _ = tokio::time::sleep(Self::MEMORY_INDEXER_MIN_WORK_GAP) => false,
        }
    }

    async fn wait_daemon_indexer_round(&self, next_retry_at: Option<tokio::time::Instant>) {
        let retry_wait = async {
            match next_retry_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = self.inner.daemon_indexer_token.cancelled() => {}
            _ = self.inner.memory_index_notify.notified() => {}
            _ = tokio::time::sleep(Self::DAEMON_INDEXER_FALLBACK_POLL) => {}
            _ = retry_wait => {}
        }
    }
}
