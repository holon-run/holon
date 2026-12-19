use super::*;

impl RuntimeHost {
    pub(super) fn ensure_runtime_recovery_coordinator(&self) {
        if self.inner.runtime_recovery_handle.lock().unwrap().is_some() {
            return;
        }
        let Some(receiver) = self.inner.runtime_recovery_rx.lock().unwrap().take() else {
            return;
        };
        let host = self.clone();
        let handle = tokio::spawn(
            async move {
                host.run_runtime_recovery_coordinator(receiver).await;
            }
            .with_current_subscriber(),
        );
        *self.inner.runtime_recovery_handle.lock().unwrap() = Some(handle);
    }

    pub(super) async fn shutdown_runtime_recovery_coordinator(&self) {
        self.inner.runtime_recovery_token.cancel();
        let handle = self.inner.runtime_recovery_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    async fn run_runtime_recovery_coordinator(
        self,
        mut receiver: mpsc::UnboundedReceiver<RuntimeRecoveryNotice>,
    ) {
        let mut recoveries = JoinSet::new();
        loop {
            tokio::select! {
                _ = self.inner.runtime_recovery_token.cancelled() => break,
                Some(notice) = receiver.recv() => {
                    if self.claim_runtime_recovery(&notice).await {
                        let host = self.clone();
                        recoveries.spawn(
                            async move {
                                host.recover_runtime_after_failure(notice).await;
                            }
                            .with_current_subscriber(),
                        );
                    }
                }
                Some(result) = recoveries.join_next(), if !recoveries.is_empty() => {
                    if let Err(error) = result {
                        tracing::warn!(error = %error, "runtime recovery task failed");
                    }
                }
            }
        }
        recoveries.abort_all();
        while recoveries.join_next().await.is_some() {}
    }

    async fn claim_runtime_recovery(&self, notice: &RuntimeRecoveryNotice) -> bool {
        let mut registry = self.inner.runtimes.write().await;
        if registry.phase != HostRuntimePhase::Open {
            return false;
        }
        let Some(entry) = registry.agents.get(&notice.agent_id) else {
            return false;
        };
        if entry.generation != notice.generation
            || *entry.phase.borrow() != AgentRuntimePhase::Terminated
            || registry
                .quarantines
                .contains(&notice.agent_id, entry.runtime.instance_incarnation())
        {
            return false;
        }
        if let Some(claim) = registry.recovering.get_mut(&notice.agent_id) {
            if notice.generation >= claim.generation {
                claim.generation = notice.generation;
                claim.retryable = notice.retryable;
                if !notice.retryable {
                    claim.notify.notify_one();
                }
            }
            return false;
        }
        if !notice.retryable {
            tracing::warn!(
                agent_id = notice.agent_id,
                generation = notice.generation,
                "runtime failure is not retryable; automatic recovery disabled"
            );
            return false;
        }
        registry.recovering.insert(
            notice.agent_id.clone(),
            RuntimeRecoveryClaim {
                generation: notice.generation,
                retryable: true,
                notify: Arc::new(Notify::new()),
            },
        );
        true
    }

    async fn clear_runtime_recovery(&self, agent_id: &str, generation: u64) {
        let mut registry = self.inner.runtimes.write().await;
        if registry
            .recovering
            .get(agent_id)
            .is_some_and(|claim| claim.generation == generation)
        {
            registry.recovering.remove(agent_id);
        }
    }

    pub(super) async fn notify_runtime_recovery(&self, agent_id: &str) {
        let notify = self
            .inner
            .runtimes
            .read()
            .await
            .recovering
            .get(agent_id)
            .map(|claim| claim.notify.clone());
        if let Some(notify) = notify {
            notify.notify_one();
        }
    }

    async fn recover_runtime_after_failure(&self, notice: RuntimeRecoveryNotice) {
        let mut generation: u64;
        let mut attempt = 0usize;
        loop {
            let claim = {
                self.inner
                    .runtimes
                    .read()
                    .await
                    .recovering
                    .get(&notice.agent_id)
                    .cloned()
            };
            let Some(claim) = claim else {
                return;
            };
            generation = claim.generation;
            if !claim.retryable {
                tracing::warn!(
                    agent_id = notice.agent_id,
                    generation,
                    "runtime failure is not retryable; automatic recovery disabled"
                );
                self.clear_runtime_recovery(&notice.agent_id, generation)
                    .await;
                return;
            }
            let delay = RUNTIME_RECOVERY_BACKOFF
                [attempt.min(RUNTIME_RECOVERY_BACKOFF.len().saturating_sub(1))];
            tokio::select! {
                _ = self.inner.runtime_recovery_token.cancelled() => {
                    self.clear_runtime_recovery(&notice.agent_id, generation).await;
                    return;
                }
                _ = tokio::time::sleep(delay) => {}
                _ = claim.notify.notified() => {}
            }
            attempt = attempt.saturating_add(1);

            match self.active_agent_identity(&notice.agent_id) {
                Ok(_) => {}
                Err(PublicAgentError::Runtime(error)) => {
                    tracing::warn!(
                        agent_id = notice.agent_id,
                        error = %error,
                        "runtime recovery identity check failed"
                    );
                    continue;
                }
                Err(_) => {
                    self.clear_runtime_recovery(&notice.agent_id, generation)
                        .await;
                    return;
                }
            }
            let state = match self
                .agent_storage_read_only(&notice.agent_id)
                .and_then(|storage| storage.read_agent())
            {
                Ok(state) => state.unwrap_or_else(|| AgentState::new(&notice.agent_id)),
                Err(error) => {
                    tracing::warn!(
                        agent_id = notice.agent_id,
                        error = %error,
                        "runtime recovery state check failed"
                    );
                    continue;
                }
            };
            if state.status == AgentStatus::Stopped {
                self.clear_runtime_recovery(&notice.agent_id, generation)
                    .await;
                return;
            }

            let existing_runtime = {
                let mut registry = self.inner.runtimes.write().await;
                if registry.phase != HostRuntimePhase::Open {
                    registry.recovering.remove(&notice.agent_id);
                    return;
                }
                let Some(claim) = registry.recovering.get(&notice.agent_id) else {
                    return;
                };
                if !claim.retryable {
                    continue;
                }
                generation = claim.generation;
                let Some(entry) = registry.agents.get(&notice.agent_id) else {
                    registry.recovering.remove(&notice.agent_id);
                    return;
                };
                let entry_generation = entry.generation;
                let entry_terminated = entry.task.is_finished()
                    || *entry.phase.borrow() == AgentRuntimePhase::Terminated;
                let accessible_runtime = entry.accepts_host_access().then(|| entry.runtime.clone());
                if entry_generation != generation {
                    if accessible_runtime.is_some() {
                        registry.recovering.remove(&notice.agent_id);
                        return;
                    }
                    continue;
                } else if entry_terminated {
                    if let Some(entry) = registry.agents.remove(&notice.agent_id) {
                        registry.retain_unproved_original_processes(&entry);
                    }
                    None
                } else {
                    accessible_runtime
                }
            };

            let runtime = match existing_runtime {
                Some(runtime) => runtime,
                None => match self
                    .activate_agent(&notice.agent_id, RuntimeActivationReason::StartupRecovery)
                    .await
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let descriptor = describe_runtime_error(&error);
                        tracing::warn!(
                            agent_id = %notice.agent_id,
                            generation,
                            attempt,
                            phase = "activation",
                            code = %descriptor.code,
                            retryable = descriptor.retryable,
                            error = %descriptor.operator_message,
                            "runtime automatic recovery activation failed"
                        );
                        continue;
                    }
                },
            };
            {
                let mut registry = self.inner.runtimes.write().await;
                if let Some(entry) = registry.agents.get(&notice.agent_id) {
                    let previous_generation = generation;
                    generation = entry.generation;
                    if registry
                        .recovering
                        .get(&notice.agent_id)
                        .is_some_and(|claim| claim.generation == previous_generation)
                    {
                        if let Some(claim) = registry.recovering.get_mut(&notice.agent_id) {
                            claim.generation = generation;
                        }
                    }
                }
            }

            match runtime.wait_for_bootstrap().await {
                Ok(()) => {
                    let recovered = {
                        let mut registry = self.inner.runtimes.write().await;
                        let claim_matches = registry
                            .recovering
                            .get(&notice.agent_id)
                            .is_some_and(|claim| claim.generation == generation && claim.retryable);
                        let runtime_is_healthy =
                            registry.agents.get(&notice.agent_id).is_some_and(|entry| {
                                entry.generation == generation && entry.accepts_host_access()
                            });
                        if claim_matches && runtime_is_healthy {
                            registry.recovering.remove(&notice.agent_id);
                            true
                        } else {
                            false
                        }
                    };
                    if !recovered {
                        continue;
                    }
                    let _ = runtime
                        .append_audit_event(
                            "runtime_loop_recovered",
                            json!({
                                "agent_id": notice.agent_id,
                                "failed_generation": notice.generation,
                                "recovered_generation": generation,
                                "attempt": attempt,
                            }),
                        )
                        .await;
                    tracing::info!(
                        agent_id = notice.agent_id,
                        attempt,
                        "agent runtime loop recovered automatically"
                    );
                    return;
                }
                Err(error) => {
                    let descriptor = describe_runtime_error(&error);
                    tracing::warn!(
                        agent_id = %notice.agent_id,
                        generation,
                        attempt,
                        phase = "bootstrap",
                        code = %descriptor.code,
                        retryable = descriptor.retryable,
                        error = %descriptor.operator_message,
                        "runtime automatic recovery bootstrap failed"
                    );
                    if !descriptor.retryable {
                        self.clear_runtime_recovery(&notice.agent_id, generation)
                            .await;
                        return;
                    }
                }
            }
        }
    }
}
