use super::*;

impl RuntimeHost {
    pub fn configured_default_agent_id(&self) -> Result<Option<String>> {
        let configured = self.config().default_agent_id.clone();
        Ok(self
            .agent_identity_record(&configured)?
            .filter(|identity| identity.status == AgentRegistryStatus::Active)
            .map(|_| configured))
    }

    /// Resolve the selected identity without constructing it. Public ingress
    /// must validate visibility before reporting bootstrap availability.
    pub async fn default_agent_for_http_route(
        &self,
        public_ingress: bool,
    ) -> std::result::Result<Option<String>, PublicAgentError> {
        let config = self.config();
        let agent_id = &config.default_agent_id;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let Some(identity) = identity.filter(|i| i.status == AgentRegistryStatus::Active) else {
            return Ok(None);
        };
        if public_ingress {
            self.public_agent_identity(agent_id)?;
        }
        if self
            .agent_is_quarantined(agent_id, identity.incarnation)
            .await
        {
            return Ok(None);
        }
        Ok(Some(agent_id.clone()))
    }

    pub fn schedule_config_reload(&self) -> Result<u64> {
        self.commit_and_schedule_config_reload(|| Ok(()))
            .map(|(_, generation)| generation)
    }

    pub async fn update_runtime_credential(
        &self,
        profile: &str,
        entry: Option<holon_config::CredentialProfileFile>,
    ) -> Result<(holon_config::CredentialProfileStatus, u64)> {
        let profile = holon_config::normalize_credential_profile_id(profile)?;
        let path = holon_config::credential_store_path(&self.config().home_dir);
        let mut pending = self.inner.mcp_host.credential_lock.lock().await;
        let previous = holon_config::load_credential_store_at(&path)?
            .profiles
            .remove(&profile);
        let (status, generation) = self.commit_and_schedule_config_reload(|| match entry {
            Some(entry) => holon_config::write_credential_profile_at(&path, &profile, entry),
            None => holon_config::remove_credential_profile_at(&path, &profile),
        })?;
        pending.entry(profile).or_insert((generation, previous)).0 = generation;
        Ok((status, generation))
    }

    /// Serialize admission with shutdown before committing; never undo another
    /// writer's work by restoring a snapshot after a failed scheduling attempt.
    fn commit_and_schedule_config_reload<T>(
        &self,
        commit: impl FnOnce() -> Result<T>,
    ) -> Result<(T, u64)> {
        let mut handle = self
            .inner
            .config_reload_handle
            .lock()
            .expect("config reload handle lock poisoned");
        if self.inner.config_reload_closed.load(Ordering::Acquire) {
            bail!("runtime config reload coordinator is shutting down");
        }
        let result = commit()?;
        self.inner
            .config_reload_state
            .store(CONFIG_RELOAD_APPLYING, Ordering::Release);
        let generation = self
            .inner
            .config_reload_requested_generation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        if handle.is_none() {
            let host = self.clone();
            *handle = Some(tokio::spawn(async move {
                host.run_config_reload_coordinator().await;
            }));
        }
        drop(handle);
        self.inner.config_reload_notify.notify_one();
        Ok((result, generation))
    }

    pub fn config_reload_status(&self) -> ConfigReloadStatus {
        // Never pair a previous failure with a newly admitted generation.
        let _admission = self
            .inner
            .config_reload_handle
            .lock()
            .expect("config reload handle lock poisoned");
        let state = match self.inner.config_reload_state.load(Ordering::Acquire) {
            CONFIG_RELOAD_APPLYING => ConfigReloadState::Applying,
            CONFIG_RELOAD_COMPLETED => ConfigReloadState::Completed,
            CONFIG_RELOAD_FAILED => ConfigReloadState::Failed,
            _ => ConfigReloadState::Idle,
        };
        ConfigReloadStatus {
            requested_generation: self
                .inner
                .config_reload_requested_generation
                .load(Ordering::Acquire),
            completed_generation: self
                .inner
                .config_reload_completed_generation
                .load(Ordering::Acquire),
            state,
            last_error: self
                .inner
                .config_reload_last_error
                .lock()
                .expect("config reload error lock poisoned")
                .clone(),
        }
    }

    async fn run_config_reload_coordinator(&self) {
        loop {
            tokio::select! {
                _ = self.inner.config_reload_token.cancelled() => return,
                _ = self.inner.config_reload_notify.notified() => {}
            }
            loop {
                let generation = self
                    .inner
                    .config_reload_requested_generation
                    .load(Ordering::Acquire);
                if generation
                    <= self
                        .inner
                        .config_reload_completed_generation
                        .load(Ordering::Acquire)
                {
                    break;
                }
                self.inner
                    .config_reload_state
                    .store(CONFIG_RELOAD_APPLYING, Ordering::Release);
                let reload_result = tokio::select! {
                    _ = self.inner.config_reload_token.cancelled() => return,
                    result = self.reload_all_agents_config_once() => result,
                };
                match reload_result {
                    Ok(()) => {
                        let updated_profiles: Vec<String> = {
                            let mut pending = self.inner.mcp_host.credential_lock.lock().await;
                            let completed: Vec<String> = pending
                                .iter()
                                .filter(|(_, (requested, _))| *requested <= generation)
                                .map(|(profile_id, _)| profile_id.clone())
                                .collect();
                            pending.retain(|_, (requested, _)| *requested > generation);
                            completed
                        };
                        if !updated_profiles.is_empty() {
                            self.invalidate_connectors_for_profiles(&updated_profiles)
                                .await;
                        }
                        self.inner
                            .config_reload_completed_generation
                            .store(generation, Ordering::Release);
                        self.inner
                            .config_reload_state
                            .store(CONFIG_RELOAD_COMPLETED, Ordering::Release);
                        *self
                            .inner
                            .config_reload_last_error
                            .lock()
                            .expect("config reload error lock poisoned") = None;
                    }
                    Err(error) => {
                        let _admission = self
                            .inner
                            .config_reload_handle
                            .lock()
                            .expect("config reload handle lock poisoned");
                        if self
                            .inner
                            .config_reload_requested_generation
                            .load(Ordering::Acquire)
                            > generation
                        {
                            continue;
                        }
                        self.inner
                            .config_reload_state
                            .store(CONFIG_RELOAD_FAILED, Ordering::Release);
                        *self
                            .inner
                            .config_reload_last_error
                            .lock()
                            .expect("config reload error lock poisoned") = Some(error.to_string());
                        tracing::warn!(
                            generation,
                            error = %error,
                            "runtime config reload failed"
                        );
                        break;
                    }
                }
            }
        }
    }

    async fn reload_all_agents_config_once(&self) -> Result<()> {
        // Keep config publication, provider handoff, and runtime activation in
        // one critical section. A runtime must never observe the ready config
        // while the host can still hand it the bootstrap provider.
        let _bootstrap_handoff_guard = self.inner.bootstrap_handoff_lock.lock().await;
        let new_config = self
            .config()
            .reload_runtime_config()
            .map_err(|e| anyhow!("failed to reload config: {}", e))?;
        let agent_handles: Vec<RuntimeHandle> = {
            let registry = self.inner.runtimes.read().await;
            registry
                .agents
                .values()
                .map(|entry| entry.runtime.clone())
                .collect()
        };
        let mut errors = Vec::new();
        for runtime in &agent_handles {
            if let Err(e) = runtime.reload_config(&new_config).await {
                tracing::warn!(error = %e, "failed to reload config for agent");
                errors.push(e.to_string());
            }
        }
        if !errors.is_empty() {
            bail!(
                "failed to reload config for {} agent runtime(s): {}",
                errors.len(),
                errors.join("; ")
            );
        }
        if new_config.default_provider_ready()
            && self.inner.bootstrap_provider_active.load(Ordering::Acquire)
        {
            *self
                .inner
                .static_provider
                .lock()
                .expect("static provider lock poisoned") = None;
            self.inner
                .bootstrap_provider_active
                .store(false, Ordering::Release);
            self.inner.bootstrap_ready_notify.notify_waiters();
        }
        // Publish only after existing runtimes accepted the new provider
        // configuration and new runtimes can no longer receive the bootstrap
        // provider.
        self.inner.registry.replace_config(new_config);
        Ok(())
    }

    async fn invalidate_connectors_for_profiles(&self, profiles: &[String]) {
        let Ok(connectors) = crate::mcp::load_effective_mcp_config(self) else {
            return;
        };
        let home = self.config().home_dir.clone();
        for (connector_id, installation) in &connectors.instances {
            let Some(bound_profile) = installation.credential_profile.as_deref() else {
                continue;
            };
            if !profiles.iter().any(|profile| profile == bound_profile) {
                continue;
            }
            let _ = self.mcp_restart_connector_sessions(connector_id).await;
            if let Err(error) = crate::mcp::schema::remove_installation_cache(&home, connector_id) {
                tracing::warn!(
                    connector_id,
                    %error,
                    "connector discovery cache eviction after credential update failed"
                );
            }
            if let Err(error) = crate::mcp::invalidate_scoped_indexes(&home, "*", connector_id) {
                tracing::warn!(
                    connector_id,
                    %error,
                    "scoped index invalidation after credential update failed"
                );
            }
        }
    }

    pub fn bootstrap_mode_active(&self) -> bool {
        self.inner.bootstrap_provider_active.load(Ordering::Acquire)
    }

    pub(super) async fn wait_for_bootstrap_ready(&self) -> Result<()> {
        loop {
            let notified = self.inner.bootstrap_ready_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.runtime_operations_token.is_cancelled() {
                return Err(anyhow::Error::new(RuntimeAdmissionClosed));
            }
            if !self.bootstrap_mode_active() {
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = self.inner.runtime_operations_token.cancelled() => {
                    return Err(anyhow::Error::new(RuntimeAdmissionClosed));
                }
                _ = notified => {}
            }
        }
    }

    pub(super) async fn shutdown_config_reload_coordinator(&self) {
        let handle = {
            let mut handle = self
                .inner
                .config_reload_handle
                .lock()
                .expect("config reload handle lock poisoned");
            self.inner
                .config_reload_closed
                .store(true, Ordering::Release);
            self.inner.config_reload_token.cancel();
            handle.take()
        };
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    pub async fn migrate_model_config_routes(
        &self,
        write: bool,
    ) -> Result<crate::model_config_migration::ModelConfigMigrationReport> {
        let config = self.config();
        if !write {
            return crate::model_config_migration::migrate_model_config_routes(
                &config.config_file_path,
                self.runtime_db(),
                false,
            );
        }
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let initial = crate::model_config_migration::prepare_model_config_migration(
                &config.config_file_path,
                host.runtime_db(),
            )?;
            if !initial.ok() {
                return Ok(initial.into_report(true));
            }
            let agent_ids = initial.affected_agent_ids();
            let mut reservations = host.reserve_agent_mutations(&agent_ids).await?;
            let mut prepared = crate::model_config_migration::prepare_model_config_migration(
                &config.config_file_path,
                host.runtime_db(),
            )?;
            anyhow::ensure!(
                prepared.affected_agent_ids() == agent_ids,
                "model migration candidates changed while reserving owners; inspect again"
            );
            if !prepared.ok() {
                return Ok(prepared.into_report(true));
            }
            let candidates = prepared.candidate_states()?;
            // File effects are outside the SQL publication gate. A file write
            // failure leaves the state command unattempted and owners ready.
            let _writer = host.context_resources().begin_write()?;
            prepared = tokio::task::spawn_blocking(move || {
                prepared.write_config()?;
                Ok::<_, anyhow::Error>(prepared)
            })
            .await
            .context("model migration config write task failed")??;
            host.commit_external_agent_states(
                &mut reservations,
                candidates,
                ids::audit_event_id(),
                || prepared.commit_agent_states(host.runtime_db()),
            )
            .await?;
            Ok(prepared.into_report(true))
        })
        .await
    }

    pub fn runtime_context_config(&self) -> ContextConfig {
        let config = self.config();
        let base = ContextConfig {
            recent_messages: config.context_window_messages,
            recent_briefs: config.context_window_briefs,
            compaction_trigger_messages: config.compaction_trigger_messages,
            compaction_keep_recent_messages: config.compaction_keep_recent_messages,
            prompt_budget_estimated_tokens: config.prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens: config.compaction_trigger_estimated_tokens,
            compaction_keep_recent_estimated_tokens: config.compaction_keep_recent_estimated_tokens,
            recent_episode_candidates: config.recent_episode_candidates,
            max_relevant_episodes: config.max_relevant_episodes,
            ..ContextConfig::default()
        };
        RuntimeModelCatalog::from_config(&config).resolved_context_config(&base, None)
    }
}
