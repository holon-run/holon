use super::*;

impl RuntimeHost {
    /// Rename any active agent on the operator control surface (display name
    /// only; the agent id and incarnation stay permanent). Visibility no
    /// longer gates this path (#5180); `Deleting`/`Deleted` fail closed.
    pub async fn rename_agent(
        &self,
        agent_id: &str,
        requested_name: &str,
        actor: &str,
        declared_caller: Option<&str>,
    ) -> std::result::Result<AgentDetail, PublicAgentError> {
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_owned()])
            .await
            .map_err(PublicAgentError::Runtime)?;
        let existing_identity = Arc::new(
            self.runtime_db()
                .agent_identities()
                .latest_for_mutation(agent_id)
                .map_err(PublicAgentError::Runtime)?
                .ok_or_else(|| PublicAgentError::NotFound {
                    agent_id: agent_id.to_owned(),
                })?,
        );
        normalize_agent_name(requested_name).map_err(|error| PublicAgentError::InvalidName {
            agent_id: agent_id.to_owned(),
            reason: error.to_string(),
        })?;
        match existing_identity.status {
            AgentRegistryStatus::Deleting => {
                return Err(PublicAgentError::Deleting {
                    agent_id: agent_id.to_owned(),
                });
            }
            AgentRegistryStatus::Deleted => {
                return Err(PublicAgentError::Deleted {
                    agent_id: agent_id.to_owned(),
                });
            }
            AgentRegistryStatus::Active => {}
        }
        let operation_id = ids::audit_event_id();
        let [reservation] = reservations.as_mut_slice() else {
            return Err(PublicAgentError::Runtime(anyhow!(
                "rename requires one owner"
            )));
        };
        reservation
            .begin_identity_rename(operation_id.clone(), existing_identity.clone())
            .map_err(PublicAgentError::Runtime)?;
        let identity =
            Self::acknowledge_started_external_metadata_with_read_facts(&mut reservations, || {
                let facts = self.runtime_db().agent_identities().rename(
                    &existing_identity,
                    requested_name,
                    actor,
                    declared_caller,
                    &operation_id,
                )?;
                let identity = facts
                    .scope
                    .identity
                    .expect("rename transaction returns its identity");
                Ok((
                    identity.clone(),
                    vec![(
                        IdentityMutationFacts {
                            identity: Some(Arc::new(identity)),
                            state: facts.scope.state,
                        },
                        Some(crate::runtime::mutation_owner::StateReadFacts {
                            queue_posture: None,
                            scheduler_events: Some(facts.scheduler_events),
                        }),
                    )],
                ))
            })
            .map_err(PublicAgentError::Runtime)?;
        self.publish_external_metadata(&mut reservations)
            .await
            .map_err(PublicAgentError::Runtime)?;
        self.agent_detail_from_identity(identity)
            .map_err(PublicAgentError::Runtime)
    }

    pub async fn create_named_agent(
        &self,
        agent_id: &str,
        template: Option<&str>,
    ) -> Result<AgentIdentityRecord> {
        let desired = AgentBootstrapDesiredState {
            execution_driver: None,
            acp_model: None,
            template: template.map(ToString::to_string),
            catalog_agent_home: None,
            workspace: None,
            model_resolution: None,
            initial_message: None,
            default_initial_message: false,
            initial_response_language: None,
        };
        let (identity, created) = self
            .ensure_named_agent(
                agent_id,
                None,
                NamedAgentExistingBehavior::Reuse,
                None,
                desired,
            )
            .await?;
        if created {
            self.reconcile_agent_bootstrap(agent_id).await?;
        }
        Ok(identity)
    }

    pub async fn create_public_named_agent(
        &self,
        agent_id: &str,
        template: Option<&str>,
        lineage_parent_agent_id: Option<&str>,
        catalog_agent_home: Option<&Path>,
    ) -> Result<AgentCreateResult> {
        // Test/compat wrapper: production user-initiated creations should
        // call `create_public_named_agent_with_name` and state whether the
        // default bootstrap initialization message is requested (#2795).
        self.create_public_named_agent_with_name(
            agent_id,
            template,
            lineage_parent_agent_id,
            catalog_agent_home,
            None,
            AgentBootstrapExecution::Inline,
            false,
        )
        .await
    }

    pub async fn create_public_named_agent_with_name(
        &self,
        agent_id: &str,
        template: Option<&str>,
        lineage_parent_agent_id: Option<&str>,
        catalog_agent_home: Option<&Path>,
        requested_name: Option<&str>,
        execution: AgentBootstrapExecution,
        default_initial_message: bool,
    ) -> Result<AgentCreateResult> {
        let desired = AgentBootstrapDesiredState {
            execution_driver: None,
            acp_model: None,
            template: template.map(ToString::to_string),
            catalog_agent_home: catalog_agent_home.map(Path::to_path_buf),
            workspace: None,
            model_resolution: None,
            initial_message: None,
            default_initial_message,
            initial_response_language: None,
        };
        self.create_public_named_agent_with_bootstrap(
            agent_id,
            lineage_parent_agent_id,
            requested_name,
            desired,
            execution,
        )
        .await
    }

    /// Control-plane creation entrypoint for user-initiated agent creation
    /// without an explicit initial message.
    ///
    /// `initial_response_language` is a one-time hint that only shapes the
    /// default bootstrap initialization reply. It is normalized here and kept
    /// as runtime-owned bootstrap metadata so a background bootstrap or a
    /// repair retry reproduces the same instruction. It never becomes an
    /// agent preference, identity field, or communication guidance.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_public_named_agent_for_user(
        &self,
        agent_id: &str,
        template: Option<&str>,
        requested_name: Option<&str>,
        execution: AgentBootstrapExecution,
        initial_response_language: Option<&str>,
        execution_driver: Option<crate::types::AgentExecutionDriver>,
        acp_model: Option<String>,
    ) -> Result<AgentCreateResult> {
        let desired = AgentBootstrapDesiredState {
            execution_driver,
            acp_model,
            template: template.map(ToString::to_string),
            catalog_agent_home: None,
            workspace: None,
            model_resolution: None,
            initial_message: None,
            default_initial_message: true,
            initial_response_language: initial_response_language
                .and_then(crate::types::normalize_initial_response_language),
        };
        self.create_public_named_agent_with_bootstrap(
            agent_id,
            None,
            requested_name,
            desired,
            execution,
        )
        .await
    }

    pub(super) async fn create_public_named_agent_with_bootstrap(
        &self,
        agent_id: &str,
        lineage_parent_agent_id: Option<&str>,
        requested_name: Option<&str>,
        desired: AgentBootstrapDesiredState,
        execution: AgentBootstrapExecution,
    ) -> Result<AgentCreateResult> {
        // A model-only HTTP request needs the template binding before admission.
        // Otherwise keep template failures in the repairable bootstrap step.
        let mut desired = desired;
        if desired.acp_model.is_some() && desired.execution_driver.is_none() {
            desired.execution_driver = self.bootstrap_execution_driver(agent_id, &desired).await?;
        }
        if desired
            .execution_driver
            .as_ref()
            .is_none_or(|driver| driver.is_native())
            && (desired.acp_model.is_some()
                || desired.execution_driver.as_ref().is_some_and(|driver| {
                    driver.harness_profile.is_some() || driver.role.is_some()
                }))
        {
            return Err(ToolError::new(
                "invalid_execution_driver",
                "acp_model, harness_profile and role require an ACP execution driver",
            )
            .with_domain(crate::runtime_error::RuntimeErrorDomain::Validation)
            .into());
        }
        // Default initialization needs a usable model provider.
        let desired = if desired.default_initial_message && !self.config().default_provider_ready()
        {
            AgentBootstrapDesiredState {
                default_initial_message: false,
                ..desired
            }
        } else {
            desired
        };
        let host = self.clone();
        let agent_id_owned = agent_id.to_string();
        let lineage_parent_agent_id = lineage_parent_agent_id.map(ToString::to_string);
        let requested_name = requested_name.map(ToString::to_string);
        let (identity, created) = self
            .run_owned_external_mutation(async move {
                let bootstrap_lock = host.agent_bootstrap_lock(&agent_id_owned);
                let _bootstrap_guard = bootstrap_lock.lock().await;
                let handoff = host.inner.bootstrap_handoff_lock.lock().await;
                let can_select_default = !host.config().default_agent_explicitly_configured
                    && host.configured_default_agent_id()?.is_none();
                let prepared = host.prepare_named_agent(
                    &agent_id_owned,
                    lineage_parent_agent_id.as_deref(),
                    NamedAgentExistingBehavior::Reject,
                    requested_name.as_deref(),
                    desired.clone(),
                )?;
                match prepared {
                    NamedAgentPreparation::Ready(identity, created) => {
                        if created && can_select_default {
                            let mut config = (*host.config()).clone();
                            config.default_agent_id = identity.agent_id.clone();
                            host.inner.registry.replace_config(config);
                        }
                        Ok((identity, created))
                    }
                    NamedAgentPreparation::Reincarnate(tombstone) => {
                        // No global handoff lock can span an owner wait.
                        drop(handoff);
                        host.reincarnate_deleted_agent(
                            tombstone,
                            lineage_parent_agent_id.as_deref(),
                            requested_name.as_deref(),
                            desired,
                        )
                        .await
                    }
                }
            })
            .await?;
        let (stage, bootstrap_summary) = match execution {
            AgentBootstrapExecution::Inline => {
                let bootstrap = self.reconcile_agent_bootstrap(agent_id).await?;
                (
                    Self::agent_create_stage(&bootstrap.summary()),
                    bootstrap.summary(),
                )
            }
            AgentBootstrapExecution::Background => match self.kick_agent_bootstrap(agent_id)? {
                AgentBootstrapKick::AlreadyComplete(bootstrap) => (
                    Self::agent_create_stage(&bootstrap.summary()),
                    bootstrap.summary(),
                ),
                AgentBootstrapKick::Started(_) => {
                    // Snapshot the durable record for the receipt; the
                    // background reconcile keeps progressing it.
                    let bootstrap = self
                        .runtime_db()
                        .agent_bootstraps()
                        .latest(agent_id)?
                        .ok_or_else(|| anyhow!("agent {agent_id} has no bootstrap state"))?;
                    (AgentCreateStage::Provisioning, bootstrap.summary())
                }
            },
        };
        Ok(AgentCreateResult {
            identity: AgentIdentityView::from_record(&identity, &self.config().default_agent_id),
            receipt: AgentCreateReceipt {
                receipt_id: ids::runtime_id("agent_create"),
                agent_id: identity.agent_id.clone(),
                name: identity.name.clone(),
                display_name: identity.display_name(),
                stage,
                lifecycle: identity.status,
                created,
                job_id: None,
                bootstrap: bootstrap_summary,
            },
        })
    }

    pub async fn append_agent_creation_audit(
        &self,
        agent_id: &str,
        identity_incarnation: u64,
        event: crate::types::AuditEvent,
    ) -> Result<()> {
        let host = self.clone();
        let agent_id = agent_id.to_owned();
        self.run_owned_external_mutation(async move {
            let mut reservations = host
                .reserve_mutation_scopes(&[(agent_id.clone(), identity_incarnation)])
                .await?;
            anyhow::ensure!(
                host.active_agent_identity(&agent_id)?.incarnation == identity_incarnation,
                "creation Audit identity incarnation differs"
            );
            // Select the original Runtime while deletion/activation is fenced.
            if let Some(runtime) = host.try_get_loaded_runtime(&agent_id).await {
                drop(reservations);
                return runtime.append_original_audit_event(event).await;
            }
            let prior = Arc::new(
                host.external_identity_facts(&reservations)?
                    .pop()
                    .context("creation Audit prior identity missing")?,
            );
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: agent_id.clone(),
                identity_incarnation,
            };
            crate::runtime::append_unloaded_audit_event(
                &host.agent_storage(&agent_id)?,
                host.runtime_db(),
                &scope,
                &prior,
                &host.inner.input_evidence_budget,
                &mut reservations[0],
                event,
            )
        })
        .await
    }

    pub(super) async fn create_agent(
        &self,
        parent_runtime: RuntimeHandle,
        request: CreateAgentRequest,
    ) -> Result<AgentCreateResult> {
        if let Some(identity) = self.agent_identity_record(&request.agent_id)? {
            if identity.status == AgentRegistryStatus::Deleting {
                let job = self
                    .runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&request.agent_id)?;
                return Err(named_agent_deletion_incomplete_error(
                    &request.agent_id,
                    job.as_ref(),
                ));
            }
            if identity.status != AgentRegistryStatus::Deleted {
                anyhow::ensure!(
                    identity.kind == AgentKind::Named
                        && self.is_persistent_independent_agent(&identity)?,
                    "agent {} already exists with an incompatible identity or lifecycle",
                    request.agent_id
                );
            } else {
                // A fully deleted id is creatable again. Fall through to
                // the creation path: it routes through the reincarnation
                // transaction when the deletion job completed and returns
                // a typed `deletion_incomplete` error otherwise.
                let job = self
                    .runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&request.agent_id)?;
                if !matches!(job.as_ref(), Some(job) if job.status == AgentDeletionStatus::Completed)
                {
                    return Err(named_agent_deletion_incomplete_error(
                        &request.agent_id,
                        job.as_ref(),
                    ));
                }
            }
            if identity.status == AgentRegistryStatus::Active {
                let bootstrap = self.reconcile_agent_bootstrap(&request.agent_id).await?;
                let bootstrap_summary = bootstrap.summary();
                return Ok(AgentCreateResult {
                    identity: AgentIdentityView::from_record(
                        &identity,
                        &self.config().default_agent_id,
                    ),
                    receipt: AgentCreateReceipt {
                        receipt_id: ids::runtime_id("agent_create"),
                        agent_id: identity.agent_id.clone(),
                        name: identity.name.clone(),
                        display_name: identity.display_name(),
                        stage: Self::agent_create_stage(&bootstrap_summary),
                        lifecycle: identity.status,
                        created: false,
                        job_id: None,
                        bootstrap: bootstrap_summary,
                    },
                });
            }
        }

        let parent_state = parent_runtime.agent_state().await?;
        let catalog_agent_home = request
            .inherit_parent_runtime
            .then(|| self.agent_data_dir(&parent_state.id));
        let workspace = request
            .inherit_parent_runtime
            .then(|| AgentBootstrapWorkspaceState {
                attached_workspaces:
                    crate::runtime::workspace::inherited_attached_workspaces_for_agent(
                        &parent_state,
                        &request.agent_id,
                    ),
                execution_profile: parent_state.execution_profile.clone(),
                inherited_model_override: parent_state.model_override.clone(),
                inherited_model_override_service_tier: parent_state.model_override_service_tier,
                inherited_model_override_reasoning_effort: parent_state
                    .model_override_reasoning_effort
                    .clone(),
            });
        let initial_message = request
            .initial_message
            .map(|text| AgentBootstrapInitialMessage {
                message_id: format!("agent_bootstrap_message:{}", request.agent_id),
                text,
                authority_class: request.authority_class,
                creator_agent_id: parent_state.id,
            });
        // #2795: creations without an explicit initial message still request
        // the default bootstrap initialization turn; the bootstrap funnel
        // drops the intent when no model provider is ready yet.
        let default_initial_message = initial_message.is_none();
        let desired = AgentBootstrapDesiredState {
            execution_driver: request.execution_driver,
            acp_model: request.acp_model,
            template: request.template,
            catalog_agent_home,
            workspace,
            model_resolution: request.model_resolution,
            initial_message,
            default_initial_message,
            initial_response_language: None,
        };
        self.create_public_named_agent_with_bootstrap(
            &request.agent_id,
            request.lineage_parent_agent_id.as_deref(),
            request.name.as_deref(),
            desired,
            AgentBootstrapExecution::Inline,
        )
        .await
    }

    pub(super) async fn ensure_named_agent(
        &self,
        agent_id: &str,
        lineage_parent_agent_id: Option<&str>,
        existing_behavior: NamedAgentExistingBehavior,
        requested_name: Option<&str>,
        desired: AgentBootstrapDesiredState,
    ) -> Result<(AgentIdentityRecord, bool)> {
        match self.prepare_named_agent(
            agent_id,
            lineage_parent_agent_id,
            existing_behavior,
            requested_name,
            desired.clone(),
        )? {
            NamedAgentPreparation::Ready(identity, created) => Ok((identity, created)),
            NamedAgentPreparation::Reincarnate(tombstone) => {
                self.reincarnate_deleted_agent(
                    tombstone,
                    lineage_parent_agent_id,
                    requested_name,
                    desired,
                )
                .await
            }
        }
    }

    fn prepare_named_agent(
        &self,
        agent_id: &str,
        lineage_parent_agent_id: Option<&str>,
        existing_behavior: NamedAgentExistingBehavior,
        requested_name: Option<&str>,
        desired: AgentBootstrapDesiredState,
    ) -> Result<NamedAgentPreparation> {
        self.validate_agent_id(agent_id)?;
        if agent_id == self.config().default_agent_id
            && self.agent_identity_record(agent_id)?.is_some()
        {
            if existing_behavior == NamedAgentExistingBehavior::Reject {
                return Err(named_agent_already_exists_error(agent_id));
            }
            if desired.template.is_some() {
                return Err(anyhow!(
                    "default agent does not support template initialization through create_named_agent"
                ));
            }
            return self
                .ensure_default_agent_identity()
                .map(|record| NamedAgentPreparation::Ready(record, false));
        }
        let existing = self.agent_identity_record(agent_id)?;
        if existing_behavior == NamedAgentExistingBehavior::Reject {
            if let Some(tombstone) = existing
                .as_ref()
                .filter(|record| record.status == AgentRegistryStatus::Deleted)
            {
                // Released ids, including former temporary children, use the
                // same fenced reincarnation transaction, not new-id allocation.
                return Ok(NamedAgentPreparation::Reincarnate(tombstone.clone()));
            }
        }
        if Self::is_temporary_agent_id(agent_id) {
            return Err(anyhow!(
                "agent id {} uses reserved temporary prefix {}",
                agent_id,
                TEMP_AGENT_PREFIX
            ));
        }
        if let Some(existing) = existing {
            if existing_behavior == NamedAgentExistingBehavior::Reject {
                if existing.status == AgentRegistryStatus::Deleting {
                    let job = self
                        .runtime_db()
                        .agent_deletions()
                        .latest_for_agent(agent_id)?;
                    return Err(named_agent_deletion_incomplete_error(
                        agent_id,
                        job.as_ref(),
                    ));
                }
                return Err(named_agent_already_exists_error(agent_id));
            }
            if existing.status != AgentRegistryStatus::Active {
                return Err(anyhow!(self
                    .active_agent_identity(agent_id)
                    .expect_err("non-active identity must be fenced")));
            }
            if existing.kind != AgentKind::Named
                || !self.is_persistent_independent_agent(&existing)?
            {
                return Err(anyhow!(
                    "agent {} already exists with a different identity type; expected a persistent independent named agent",
                    agent_id
                ));
            }
            if desired.template.is_some() {
                return Err(anyhow!(
                    "agent {} already exists; template initialization only applies when creating a new agent",
                    agent_id
                ));
            }
            return Ok(NamedAgentPreparation::Ready(existing, false));
        }
        let normalized_name = requested_name
            .map(|name| {
                normalize_agent_name(name)
                    .map_err(|error| named_agent_invalid_name_error(agent_id, error))
            })
            .transpose()?;
        ensure_agent_home_layout(&self.agent_data_dir(agent_id)).map_err(|error| {
            named_agent_create_failed_error(agent_id, AgentCreateStage::Profiled, error)
        })?;
        let mut record = AgentIdentityRecord::new(
            agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        )
        .with_lineage_parent_agent_id(lineage_parent_agent_id.map(ToString::to_string));
        record.name = normalized_name;
        let bootstrap = AgentBootstrapRecord::new(agent_id, desired);
        let relations = independent_creation_records(
            &record,
            lineage_parent_agent_id,
            AgentCanonicalDurability::Persistent,
        );
        self.runtime_db()
            .agent_identities()
            .create_with_bootstrap_and_relations(&record, &bootstrap, &relations)
            .map_err(|error| {
                if error.to_string().contains("agent_identity_conflict") {
                    return named_agent_already_exists_error(agent_id);
                }
                named_agent_create_failed_error(agent_id, AgentCreateStage::Reserved, error)
            })?;
        self.cache_agent_identity(&record)?;
        Ok(NamedAgentPreparation::Ready(record, true))
    }

    /// Creates a new incarnation of a fully deleted agent id. The latest
    /// deletion job must be `Completed`; anything else (in-flight, failed,
    /// or missing) fails closed with a typed `deletion_incomplete` error.
    /// The new incarnation is a fresh agent: new AgentHome bootstrap, no
    /// inherited WorkItems, tasks, waits, timers, triggers, or lineage
    /// beyond the explicitly requested parent.
    async fn reincarnate_deleted_agent(
        &self,
        tombstone: AgentIdentityRecord,
        lineage_parent_agent_id: Option<&str>,
        requested_name: Option<&str>,
        desired: AgentBootstrapDesiredState,
    ) -> Result<(AgentIdentityRecord, bool)> {
        let agent_id = tombstone.agent_id.clone();
        let mut reservations = self
            .reserve_mutation_scopes(&[
                (agent_id.clone(), tombstone.incarnation),
                (agent_id.clone(), tombstone.incarnation.saturating_add(1)),
            ])
            .await?;
        let current = self
            .runtime_db()
            .agent_identities()
            .latest(&agent_id)?
            .context("agent tombstone disappeared while reserving reincarnation")?;
        anyhow::ensure!(
            current.incarnation == tombstone.incarnation
                && current.status == AgentRegistryStatus::Deleted,
            "agent_reincarnation_rejected: tombstone changed while reserving owners"
        );
        match self
            .runtime_db()
            .agent_deletions()
            .check_recreation_cleanup(&tombstone)
        {
            Ok(None) => {}
            Ok(Some((job, true))) => {
                self.notify_deletion_coordinator();
                return Err(named_agent_cleanup_repair_started_error(&agent_id, &job));
            }
            Ok(Some((job, false))) => {
                return Err(named_agent_deletion_incomplete_error(&agent_id, Some(&job)));
            }
            Err(reason) => {
                return Err(ToolError::new(
                    "deletion_incomplete",
                    format!("agent {agent_id} cannot be recreated: {reason}"),
                )
                .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
                .with_details(json!({
                    "agent_id": agent_id,
                    "incarnation": tombstone.incarnation,
                    "repair_admitted": false,
                }))
                .with_recovery_hint(
                    "inspect the agent delete-status and have an operator verify the deletion job, cleanup proof and ownership before retrying create",
                )
                .into());
            }
        }
        let normalized_name = requested_name
            .map(|name| {
                normalize_agent_name(name)
                    .map_err(|error| named_agent_invalid_name_error(&agent_id, error))
            })
            .transpose()?;
        {
            let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
            let home_dir = self.agent_data_dir(&agent_id);
            if home_dir.symlink_metadata().is_ok() {
                let quarantine_root = self.config().data_dir.join("agents_quarantine");
                std::fs::create_dir_all(&quarantine_root).map_err(|error| {
                    named_agent_create_failed_error(
                        &agent_id,
                        AgentCreateStage::Profiled,
                        anyhow::Error::new(error),
                    )
                })?;
                let safe_name: String = agent_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let quarantine_dest = quarantine_root.join(format!(
                    "{safe_name}-inc{}-{}",
                    tombstone.incarnation,
                    chrono::Utc::now().timestamp_millis()
                ));
                std::fs::rename(&home_dir, &quarantine_dest).map_err(|error| {
                    named_agent_create_failed_error(
                        &agent_id,
                        AgentCreateStage::Profiled,
                        anyhow::Error::new(error),
                    )
                })?;
                let _ = self.runtime_db().transaction(|tx| {
                    crate::runtime_db::evidence::append_audit_event_tx(
                        tx,
                        None,
                        &crate::types::AuditEvent::legacy(
                            "agent_home_quarantined_for_reincarnation",
                            json!({
                                "agent_id": agent_id,
                                "previous_incarnation": tombstone.incarnation,
                                "quarantine_path": quarantine_dest,
                            }),
                        ),
                    )?;
                    Ok(())
                });
            }
            ensure_agent_home_layout(&home_dir).map_err(|error| {
                named_agent_create_failed_error(&agent_id, AgentCreateStage::Profiled, error)
            })?;
        }
        let scope_count = reservations.len();
        let mut acknowledged = None;
        let committed = self
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let identity = self
                    .runtime_db()
                    .agent_identities()
                    .reincarnate_with_bootstrap_and_relations(
                        &agent_id,
                        "agent_create",
                        &self.inner.input_evidence_budget,
                        |tombstone| {
                            let mut record = AgentIdentityRecord::new(
                                &agent_id,
                                AgentKind::Named,
                                AgentVisibility::Public,
                                AgentOwnership::SelfOwned,
                                AgentProfilePreset::PublicNamed,
                                None,
                                None,
                            )
                            .with_lineage_parent_agent_id(
                                lineage_parent_agent_id.map(ToString::to_string),
                            );
                            let now = std::cmp::max(
                                chrono::Utc::now(),
                                tombstone.updated_at + chrono::Duration::nanoseconds(1),
                            );
                            record.name = normalized_name.clone();
                            record.incarnation = tombstone.incarnation.saturating_add(1);
                            record.revision = tombstone.revision.saturating_add(1);
                            record.created_at = now;
                            record.updated_at = now;
                            let bootstrap = AgentBootstrapRecord::new(&agent_id, desired.clone());
                            let relations = independent_creation_records(
                                &record,
                                lineage_parent_agent_id,
                                AgentCanonicalDurability::Persistent,
                            );
                            (record, bootstrap, relations)
                        },
                    )?;
                let facts = (0..scope_count)
                    .map(|_| IdentityMutationFacts {
                        identity: Some(Arc::new(identity.clone())),
                        state: None,
                    })
                    .collect();
                acknowledged = Some(identity.clone());
                Ok((identity, facts))
            })
            .await;
        let identity = match committed {
            Ok(identity) => Ok(identity),
            Err(error) => match acknowledged {
                Some(identity) => self
                    .reconcile_external_mutations(&mut reservations)
                    .await
                    .map(|()| identity),
                None => Err(error),
            },
        }
        .map_err(|error| {
            let message = error.to_string();
            if message.contains("agent_reincarnation_rejected") {
                // The tombstone or deletion job changed concurrently;
                // re-read the job so the typed error carries fresh state.
                let job = self
                    .runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&agent_id)
                    .ok()
                    .flatten();
                return named_agent_deletion_incomplete_error(&agent_id, job.as_ref());
            }
            named_agent_create_failed_error(&agent_id, AgentCreateStage::Reserved, error)
        })?;
        drop(reservations);
        self.drain_retired_runtime(&agent_id, tombstone.incarnation)
            .await?;
        Ok((identity, true))
    }
}
