use super::*;

impl RuntimeHost {
    pub(crate) fn agent_bootstrap_lock(&self, agent_id: &str) -> Arc<AsyncMutex<()>> {
        self.inner
            .bootstrap_locks
            .lock()
            .expect("agent bootstrap locks poisoned")
            .entry(agent_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Kick (or attach to) the background bootstrap reconcile for an agent.
    ///
    /// The durable `agent_bootstraps` record stays the source of truth; the
    /// returned receiver resolves once the background reconcile finishes, so
    /// HTTP job projections can follow it without owning the lifecycle.
    pub fn kick_agent_bootstrap(&self, agent_id: &str) -> Result<AgentBootstrapKick> {
        let bootstrap = self
            .runtime_db()
            .agent_bootstraps()
            .latest(agent_id)?
            .ok_or_else(|| anyhow!("agent {agent_id} has no bootstrap state"))?;
        if bootstrap.summary().status == AgentBootstrapStatus::Ready {
            return Ok(AgentBootstrapKick::AlreadyComplete(bootstrap));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let should_spawn = {
            let mut waiters = self.inner.bootstrap_reconcile_waiters.lock().unwrap();
            let entry = waiters.entry(agent_id.to_string()).or_default();
            let should_spawn = entry.is_empty();
            entry.push(tx);
            should_spawn
        };
        if should_spawn {
            let host = self.clone();
            let owned_agent_id = agent_id.to_string();
            let spawn_result = self.start_runtime_operation(async move {
                let result = host.reconcile_agent_bootstrap(&owned_agent_id).await;
                if let Err(error) = result.as_ref() {
                    tracing::warn!(
                        agent_id = %owned_agent_id,
                        error = %error,
                        "background agent bootstrap reconcile failed"
                    );
                }
                let outcome = match result {
                    Ok(record) => Ok(record),
                    Err(error) => Err(error.to_string()),
                };
                host.finish_background_bootstrap_reconcile(&owned_agent_id, &outcome);
                Ok(())
            });
            if let Err(error) = spawn_result {
                // Admission closed: fail the waiters now. The durable record
                // keeps the pending state for the startup sweep or a later
                // kick to resume.
                self.finish_background_bootstrap_reconcile(agent_id, &Err(error.to_string()));
            }
        }
        Ok(AgentBootstrapKick::Started(rx))
    }

    fn finish_background_bootstrap_reconcile(
        &self,
        agent_id: &str,
        result: &std::result::Result<AgentBootstrapRecord, String>,
    ) {
        let waiters = self
            .inner
            .bootstrap_reconcile_waiters
            .lock()
            .unwrap()
            .remove(agent_id);
        let payload = match result {
            Ok(record) => Ok(record.clone()),
            Err(error) => Err(error.to_string()),
        };
        if let Some(waiters) = waiters {
            for waiter in waiters {
                let _ = waiter.send(payload.clone());
            }
        }
    }

    /// Resume bootstrap reconciles whose frontier step never recorded a
    /// result (interrupted by a request cancellation or a process restart).
    /// Returns how many background reconciles were kicked.
    ///
    /// #4713: the sweep is narrowed to agents holding in-flight startup
    /// obligations (queue entries, active tasks, active timers, wait
    /// rechecks) plus the configured default agent. Dormant historical
    /// agents stay cold until their first request or event bootstraps them.
    pub fn sweep_pending_agent_bootstraps(&self) -> Result<usize> {
        let obligated = self.startup_recovery_obligation_agent_ids()?;
        let default_agent_id = self.config().default_agent_id.clone();
        let candidates = self.runtime_db().agent_bootstraps().pending_frontier()?;
        let mut kicked = 0usize;
        for bootstrap in candidates {
            let active = self
                .agent_identity_record(&bootstrap.agent_id)?
                .is_some_and(|identity| identity.status == AgentRegistryStatus::Active);
            if !active {
                tracing::debug!(
                    agent_id = %bootstrap.agent_id,
                    "skipping pending bootstrap sweep for inactive agent"
                );
                continue;
            }
            if bootstrap.agent_id != default_agent_id && !obligated.contains(&bootstrap.agent_id) {
                tracing::debug!(
                    agent_id = %bootstrap.agent_id,
                    "skipping pending bootstrap sweep for dormant agent without startup obligations"
                );
                continue;
            }
            match self.kick_agent_bootstrap(&bootstrap.agent_id) {
                Ok(AgentBootstrapKick::Started(_)) => kicked += 1,
                Ok(AgentBootstrapKick::AlreadyComplete(_)) => {}
                Err(error) => {
                    tracing::warn!(
                        agent_id = %bootstrap.agent_id,
                        error = %error,
                        "pending bootstrap sweep kick failed"
                    );
                }
            }
        }
        Ok(kicked)
    }

    pub(super) fn agent_create_stage(summary: &AgentBootstrapSummary) -> AgentCreateStage {
        if summary.status == AgentBootstrapStatus::Ready {
            AgentCreateStage::Bootstrapped
        } else {
            AgentCreateStage::Degraded
        }
    }

    pub(super) async fn reconcile_agent_bootstrap(
        &self,
        agent_id: &str,
    ) -> Result<AgentBootstrapRecord> {
        let lock = self.agent_bootstrap_lock(agent_id);
        let _guard = lock.lock().await;
        let identity = self
            .agent_identity_record(agent_id)?
            .ok_or_else(|| anyhow!("agent {agent_id} not found"))?;
        anyhow::ensure!(
            identity.status == AgentRegistryStatus::Active,
            "agent {agent_id} cannot be repaired while it is {:?}",
            identity.status
        );
        let mut bootstrap = self
            .runtime_db()
            .agent_bootstraps()
            .latest(agent_id)?
            .ok_or_else(|| anyhow!("agent {agent_id} has no bootstrap state to repair"))?;
        anyhow::ensure!(
            match bootstrap.incarnation {
                Some(value) => value == identity.incarnation,
                None =>
                    identity.incarnation == 1
                        || bootstrap.summary().status == AgentBootstrapStatus::Ready,
            },
            "agent_bootstrap_stale_identity"
        );

        if bootstrap.template.status != AgentBootstrapStepStatus::Succeeded {
            let result = self.apply_agent_template_bootstrap(&bootstrap).await;
            self.record_agent_bootstrap_result(
                &mut bootstrap,
                AgentBootstrapStepKind::Template,
                result,
            )?;
        }
        if bootstrap.template.status != AgentBootstrapStepStatus::Succeeded {
            return Ok(bootstrap);
        }
        if bootstrap.runtime.status != AgentBootstrapStepStatus::Succeeded {
            // Legacy installations may explicitly recreate the configured
            // default agent while provider setup is still in progress. The
            // runtime task cannot finish bootstrap until the host releases
            // its bootstrap provider, so waiting here would deadlock the
            // setup request itself. Leave runtime bootstrap pending and let
            // the normal activation/repair path resume after setup.
            if self.bootstrap_mode_active() && agent_id == self.config().default_agent_id {
                return Ok(bootstrap);
            }
            let result = async {
                let runtime = self
                    .activate_agent(agent_id, RuntimeActivationReason::AgentLifecycle)
                    .await?;
                runtime.wait_for_bootstrap().await?;
                let driver = self
                    .bootstrap_execution_driver(agent_id, &bootstrap.desired)
                    .await?;
                if let Some(driver) = driver.filter(|driver| !driver.is_native()) {
                    runtime.apply_execution_driver(driver).await?;
                    if let Some(model) = bootstrap
                        .desired
                        .acp_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        self.runtime_db()
                            .set_acp_model_request(identity.clone(), Some(model.to_owned()))
                            .await?;
                    }
                }
                Ok(())
            }
            .await;
            self.record_agent_bootstrap_result(
                &mut bootstrap,
                AgentBootstrapStepKind::Runtime,
                result,
            )?;
        }
        if bootstrap.runtime.status != AgentBootstrapStepStatus::Succeeded {
            return Ok(bootstrap);
        }
        if bootstrap.workspace.status != AgentBootstrapStepStatus::Succeeded {
            let result = self.apply_agent_workspace_bootstrap(&bootstrap).await;
            self.record_agent_bootstrap_result(
                &mut bootstrap,
                AgentBootstrapStepKind::Workspace,
                result,
            )?;
        }
        if bootstrap.workspace.status != AgentBootstrapStepStatus::Succeeded {
            return Ok(bootstrap);
        }
        if bootstrap.model.status != AgentBootstrapStepStatus::Succeeded {
            let result = self.apply_agent_model_bootstrap(&bootstrap).await;
            self.record_agent_bootstrap_result(
                &mut bootstrap,
                AgentBootstrapStepKind::Model,
                result,
            )?;
        }
        if bootstrap.model.status != AgentBootstrapStepStatus::Succeeded {
            return Ok(bootstrap);
        }
        if bootstrap.initial_message.status != AgentBootstrapStepStatus::Succeeded {
            let result = self.apply_agent_initial_message_bootstrap(&bootstrap).await;
            self.record_agent_bootstrap_result(
                &mut bootstrap,
                AgentBootstrapStepKind::InitialMessage,
                result,
            )?;
        }
        Ok(bootstrap)
    }

    pub(super) fn record_agent_bootstrap_result(
        &self,
        bootstrap: &mut AgentBootstrapRecord,
        kind: AgentBootstrapStepKind,
        result: Result<()>,
    ) -> Result<()> {
        let expected_revision = bootstrap.revision;
        let expected_incarnation = self.active_agent_identity(&bootstrap.agent_id)?.incarnation;
        anyhow::ensure!(
            bootstrap
                .incarnation
                .is_none_or(|value| value == expected_incarnation),
            "agent_bootstrap_stale_identity"
        );
        let now = Utc::now();
        let succeeded = result.is_ok();
        {
            let step = agent_bootstrap_step_mut(bootstrap, kind);
            step.attempts = step.attempts.saturating_add(1);
            step.updated_at = now;
            match result {
                Ok(()) => {
                    step.status = AgentBootstrapStepStatus::Succeeded;
                    step.last_error = None;
                }
                Err(error) => {
                    step.status = AgentBootstrapStepStatus::Failed;
                    step.last_error = Some(bounded_bootstrap_error(&error));
                }
            }
        }
        if succeeded && matches!(kind, AgentBootstrapStepKind::InitialMessage) {
            bootstrap.desired.initial_message = None;
        }
        bootstrap.revision = bootstrap.revision.saturating_add(1);
        bootstrap.updated_at = now;
        self.runtime_db().agent_bootstraps().update_if_current(
            bootstrap,
            expected_revision,
            expected_incarnation,
        )
    }

    pub(super) async fn apply_agent_template_bootstrap(
        &self,
        bootstrap: &AgentBootstrapRecord,
    ) -> Result<()> {
        let agent_home = self.agent_data_dir(&bootstrap.agent_id);
        let agents_md = agent_home.join("AGENTS.md");
        // `None` means blank initialization (no role template).
        let expected_selector = bootstrap.desired.template.as_deref();
        let provenance_path = template_provenance_path(&agent_home);
        if provenance_path.is_file() {
            let content = fs::read_to_string(&provenance_path)?;
            let provenance: TemplateProvenanceRecord = serde_json::from_str(&content)?;
            // Legacy agents created before blank initialization existed recorded
            // the implicit `holon-default` fallback while `desired.template`
            // stayed unset. Accept that provenance for a blank bootstrap so an
            // upgrade never raises a spurious template conflict.
            let selector_matches = provenance.selector.as_deref() == expected_selector
                || (expected_selector.is_none()
                    && provenance.selector.as_deref() == Some(DEFAULT_AGENT_TEMPLATE_ID));
            anyhow::ensure!(
                selector_matches,
                "agent {} template conflict: expected {:?}, found {:?}",
                bootstrap.agent_id,
                expected_selector,
                provenance.selector
            );
            anyhow::ensure!(
                agents_md.is_file(),
                "agent {} template marker exists but AGENTS.md is missing",
                bootstrap.agent_id
            );
            return Ok(());
        }
        if agents_md.exists() {
            // Distinguish a runtime half-materialized template (crash or
            // cancelled request mid-install) from genuine user content using
            // the runtime-owned staging record.
            let recovered =
                crate::agent_template::recover_template_staging(&agent_home, expected_selector)
                    .map_err(|error| {
                        anyhow!(
                            "agent {} template staging recovery failed: {error}",
                            bootstrap.agent_id
                        )
                    })?;
            anyhow::ensure!(
                recovered,
                "agent {} AGENTS.md already exists without a runtime template marker; repair refuses to overwrite user content",
                bootstrap.agent_id
            );
        }
        let config = self.config();
        let template_home = config
            .user_home_dir
            .as_deref()
            .unwrap_or(config.home_dir.as_path());
        if let Some(template) = bootstrap.desired.template.as_deref() {
            if let Some(catalog_agent_home) = bootstrap.desired.catalog_agent_home.as_deref() {
                ensure_agent_home_agents_md_from_template_with_catalog(
                    &agent_home,
                    template_home,
                    catalog_agent_home,
                    template,
                )
                .await?;
            } else {
                ensure_agent_home_agents_md_from_template_with_home(
                    &agent_home,
                    template_home,
                    template,
                )
                .await?;
            }
        } else {
            ensure_agent_home_agents_md_without_template_with_home(&agent_home, template_home)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn bootstrap_execution_driver(
        &self,
        agent_id: &str,
        desired: &AgentBootstrapDesiredState,
    ) -> Result<Option<crate::types::AgentExecutionDriver>> {
        if let Some(driver) = &desired.execution_driver {
            return Ok(Some(driver.clone()));
        }
        let Some(template) = desired.template.as_deref() else {
            return Ok(None);
        };
        let config = self.config();
        let home = config.user_home_dir.as_deref().unwrap_or(&config.home_dir);
        let agent_home = self.agent_data_dir(agent_id);
        let catalog = desired.catalog_agent_home.as_deref().unwrap_or(&agent_home);
        crate::agent_template::execution_driver_for_template(Some(home), catalog, template).await
    }

    async fn apply_agent_workspace_bootstrap(
        &self,
        bootstrap: &AgentBootstrapRecord,
    ) -> Result<()> {
        let Some(desired) = bootstrap.desired.workspace.as_ref() else {
            return Ok(());
        };
        let runtime = self.get_or_create_agent(&bootstrap.agent_id).await?;
        let current = runtime.agent_state().await?;
        if current.attached_workspaces == desired.attached_workspaces
            && current.execution_profile == desired.execution_profile
            && current.model_override == desired.inherited_model_override
            && current.model_override_reasoning_effort
                == desired.inherited_model_override_reasoning_effort
            && current.model_override_service_tier == desired.inherited_model_override_service_tier
        {
            return Ok(());
        }
        let default_state = AgentState::new(bootstrap.agent_id.clone());
        let initial_workspaces = vec![crate::types::agent_home_workspace_id(&bootstrap.agent_id)];
        anyhow::ensure!(
            (current.attached_workspaces == default_state.attached_workspaces
                || current.attached_workspaces == initial_workspaces)
                && current.execution_profile == default_state.execution_profile
                && current.model_override == default_state.model_override
                && current.model_override_reasoning_effort
                    == default_state.model_override_reasoning_effort
                && current.model_override_service_tier == default_state.model_override_service_tier,
            "agent {} workspace/profile changed after creation; repair refuses to overwrite user state",
            bootstrap.agent_id
        );
        runtime
            .apply_bootstrap_workspace_state(
                desired.attached_workspaces.clone(),
                desired.execution_profile.clone(),
                desired.inherited_model_override.clone(),
                desired.inherited_model_override_reasoning_effort.clone(),
                desired.inherited_model_override_service_tier,
            )
            .await
    }

    async fn apply_agent_model_bootstrap(&self, bootstrap: &AgentBootstrapRecord) -> Result<()> {
        let Some(resolution) = bootstrap.desired.model_resolution.as_ref() else {
            return Ok(());
        };
        let runtime = self.get_or_create_agent(&bootstrap.agent_id).await?;
        let current = runtime.agent_state().await?;
        if resolution.resolution_status == AgentModelResolutionStatus::Inherited {
            return Ok(());
        }
        let provider = crate::config::ProviderId::parse(&resolution.resolved_provider)?;
        let expected = crate::config::ModelRouteRef::from_legacy_model_ref(
            &crate::config::ModelRef::new(provider, resolution.resolved_model.clone()),
        );
        let expected_reasoning_effort = resolution
            .resolved_parameters
            .as_ref()
            .and_then(|parameters| parameters.get("reasoning_effort"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if current.model_override.as_ref() == Some(&expected)
            && current.model_override_reasoning_effort == expected_reasoning_effort
        {
            return Ok(());
        }
        let inherited_model = bootstrap
            .desired
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.inherited_model_override.as_ref());
        let inherited_effort = bootstrap
            .desired
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.inherited_model_override_reasoning_effort.as_ref());
        let inherited_tier = bootstrap
            .desired
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.inherited_model_override_service_tier);
        anyhow::ensure!(
            current.model_override_service_tier == inherited_tier
                && current.model_override.as_ref() == inherited_model
                && current.model_override_reasoning_effort.as_ref() == inherited_effort,
            "agent {} model changed after creation; repair refuses to overwrite user state",
            bootstrap.agent_id
        );
        apply_spawn_model_resolution(&runtime, resolution).await
    }

    pub(super) async fn apply_agent_initial_message_bootstrap(
        &self,
        bootstrap: &AgentBootstrapRecord,
    ) -> Result<()> {
        let synthesized_default = bootstrap.desired.initial_message.is_none();
        let initial = match bootstrap.desired.initial_message.clone() {
            Some(initial) => initial,
            None if bootstrap.desired.default_initial_message => {
                default_agent_bootstrap_initial_message(bootstrap)
            }
            None => return Ok(()),
        };
        let runtime = self.get_or_create_agent(&bootstrap.agent_id).await?;
        anyhow::ensure!(
            match bootstrap.incarnation {
                Some(incarnation) => runtime.instance_incarnation() == incarnation,
                None => runtime.instance_incarnation() == 1,
            },
            "agent_bootstrap_stale_identity"
        );
        let mut message = MessageEnvelope::new(
            bootstrap.agent_id.clone(),
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "spawn_agent".into(),
            },
            initial.authority_class,
            Priority::Normal,
            MessageBody::Text {
                text: initial.text.clone(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.id = initial.message_id.clone();
        let mut metadata = json!({
            "spawn_preset": AgentProfilePreset::PublicNamed,
            "creator_agent_id": initial.creator_agent_id,
            "spawned_agent_id": bootstrap.agent_id,
            "bootstrap": true,
        });
        if synthesized_default {
            metadata["bootstrap_default"] = json!(true);
        }
        message.metadata = Some(metadata);
        runtime.enqueue(message).await?;
        Ok(())
    }

    pub async fn repair_public_agent(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentDetail, PublicAgentError> {
        let identity = self.public_agent_identity(agent_id)?;
        match identity.status {
            AgentRegistryStatus::Active => {}
            AgentRegistryStatus::Deleting => {
                return Err(PublicAgentError::Deleting {
                    agent_id: agent_id.to_string(),
                });
            }
            AgentRegistryStatus::Deleted => {
                return Err(PublicAgentError::Deleted {
                    agent_id: agent_id.to_string(),
                });
            }
        }
        self.reconcile_agent_bootstrap(agent_id)
            .await
            .map_err(PublicAgentError::Runtime)?;
        self.public_agent_detail(agent_id)
    }

    /// Kick a background bootstrap reconcile for a public agent and return
    /// the current detail snapshot. The optional receiver resolves when the
    /// background reconcile finishes; `None` means bootstrap was already
    /// complete and nothing was started.
    pub async fn repair_public_agent_background(
        &self,
        agent_id: &str,
    ) -> std::result::Result<
        (
            AgentDetail,
            Option<tokio::sync::oneshot::Receiver<Result<AgentBootstrapRecord, String>>>,
        ),
        PublicAgentError,
    > {
        let identity = self.public_agent_identity(agent_id)?;
        match identity.status {
            AgentRegistryStatus::Active => {}
            AgentRegistryStatus::Deleting => {
                return Err(PublicAgentError::Deleting {
                    agent_id: agent_id.to_string(),
                });
            }
            AgentRegistryStatus::Deleted => {
                return Err(PublicAgentError::Deleted {
                    agent_id: agent_id.to_string(),
                });
            }
        }
        let kick = self
            .kick_agent_bootstrap(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let detail = self.public_agent_detail(agent_id)?;
        let receiver = match kick {
            AgentBootstrapKick::AlreadyComplete(_) => None,
            AgentBootstrapKick::Started(receiver) => Some(receiver),
        };
        Ok((detail, receiver))
    }

    pub fn ensure_default_agent_identity(&self) -> Result<AgentIdentityRecord> {
        let identity = self.inner.registry.ensure_default_agent_identity()?;
        self.prepare_agent_list_identity(&identity);
        Ok(identity)
    }

    pub(super) fn ensure_legacy_public_agent_bootstraps(&self) -> Result<()> {
        // Non-Active identities must not regain legacy bootstrap rows:
        // deletion purges `agent_bootstraps` as private history, and
        // restoring a row for a Deleting/Deleted identity recreates residue.
        let axes = self
            .runtime_db()
            .agent_canonical_relations()
            .active_attachment_and_durability_map()?;
        for identity in self
            .inner
            .registry
            .agent_identity_records()?
            .into_iter()
            .filter(|record| record.status == AgentRegistryStatus::Active)
        {
            let (attachment, durability) = axes
                .get(&identity.agent_id)
                .copied()
                .unwrap_or((None, None));
            if identity.kind != AgentKind::Named
                || !is_persistent_independent_from_axes(&identity, attachment, durability)
                || self
                    .runtime_db()
                    .agent_bootstraps()
                    .latest(&identity.agent_id)?
                    .is_some()
            {
                continue;
            }
            self.runtime_db()
                .agent_bootstraps()
                .upsert(&AgentBootstrapRecord::legacy_ready(&identity.agent_id))?;
        }
        Ok(())
    }

    pub(super) async fn ensure_default_agent_home_initialized(&self) -> Result<()> {
        let config = self.config();
        let agent_home = self.agent_data_dir(&config.default_agent_id);
        let template_home = config
            .user_home_dir
            .as_deref()
            .unwrap_or(config.home_dir.as_path());
        // The zero-config default agent is the operator's main entry point, so
        // it is initialized from the hidden `holon-default` template
        // explicitly. Resolve the hidden builtin directly so a user template
        // that reuses the id cannot shadow the main-entry role. Blank
        // initialization is reserved for callers that omit `template`.
        let _ = ensure_agent_home_agents_md_from_builtin_template(
            &agent_home,
            template_home,
            DEFAULT_AGENT_TEMPLATE_ID,
        )
        .await?;
        Ok(())
    }
}
