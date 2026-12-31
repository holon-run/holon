use super::*;

impl RuntimeHost {
    pub async fn preview_public_agent_prompt(
        &self,
        agent_id: &str,
        text: String,
        authority_class: AuthorityClass,
        budget_override: Option<usize>,
    ) -> std::result::Result<EffectivePrompt, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        self.preview_agent_prompt_from_storage(&identity, text, authority_class, budget_override)
            .await
            .map_err(|error| map_preview_agent_error(agent_id, error))
    }

    pub async fn preview_agent_prompt(
        &self,
        agent_id: &str,
        text: String,
        authority_class: AuthorityClass,
    ) -> Result<EffectivePrompt> {
        self.validate_agent_id(agent_id)?;
        let identity = if agent_id == self.config().default_agent_id {
            self.agent_identity_record(agent_id)?
                .ok_or_else(|| anyhow!("default agent {} has not been created yet", agent_id))?
        } else {
            self.agent_identity_record(agent_id)?.ok_or_else(|| {
                anyhow!(
                    "agent {} not found; create it first with 'holon agent create {}'",
                    agent_id,
                    agent_id
                )
            })?
        };
        self.active_agent_identity(agent_id)
            .map_err(anyhow::Error::new)?;
        self.preview_agent_prompt_from_storage(&identity, text, authority_class, None)
            .await
    }

    pub async fn preview_agent_prompt_with_budget(
        &self,
        agent_id: &str,
        text: String,
        authority_class: AuthorityClass,
        budget: usize,
    ) -> Result<EffectivePrompt> {
        self.validate_agent_id(agent_id)?;
        let identity = self.agent_identity_record(agent_id)?.ok_or_else(|| {
            anyhow!(
                "agent {agent_id} not found; create it first with 'holon agent create {agent_id}'"
            )
        })?;
        self.active_agent_identity(agent_id)
            .map_err(anyhow::Error::new)?;
        self.preview_agent_prompt_from_storage(&identity, text, authority_class, Some(budget))
            .await
    }

    pub fn public_agent_boundary_metadata(
        &self,
        agent_id: &str,
    ) -> std::result::Result<Value, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        self.agent_boundary_metadata_from_storage(&identity)
            .map_err(PublicAgentError::Runtime)
    }

    async fn preview_agent_prompt_from_storage(
        &self,
        identity: &AgentIdentityRecord,
        text: String,
        authority_class: AuthorityClass,
        budget_override: Option<usize>,
    ) -> Result<EffectivePrompt> {
        use crate::runtime_db::cached_scoped_evidence_reader::{
            CachedScopedEvidenceReader, PreviewAgentDeletingOrRetiredError, PreviewDeletionFence,
            PreviewDeletionVerdict, TranscriptHistoryMode,
        };

        let storage = self.agent_storage_read_only(&identity.agent_id)?;
        let agent_home = self.agent_data_dir(&identity.agent_id);
        let message = MessageEnvelope::new(
            identity.agent_id.clone(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("debug_prompt".into()),
                actor_display_name: None,
            },
            authority_class,
            Priority::Normal,
            MessageBody::Text { text },
        )
        .with_admission(
            MessageDeliverySurface::CliPrompt,
            AdmissionContext::LocalProcess,
        );
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: identity.agent_id.clone(),
            identity_incarnation: identity.incarnation,
        };
        let db = self.runtime_db();

        for attempt in 0..3 {
            let config = self.config();
            let mut context_config = self.runtime_context_config();
            if let Some(budget) = budget_override {
                context_config.prompt_budget_estimated_tokens = budget;
            }
            let mut time_reserved_config = context_config.clone();
            time_reserved_config.prompt_budget_estimated_tokens = context_config
                .prompt_budget_estimated_tokens
                .checked_sub(crate::prompt::time::RUNTIME_TIME_RESERVED_TOKENS)
                .ok_or_else(|| anyhow!("context budget cannot reserve runtime time"))?;

            let acquisition_timer = crate::diagnostics::attribution::CONTEXT_ACQUIRE.start();
            let (actual_identity, effective_state, capability_policy, records, deletion_fence) =
                db.with_read(|connection| {
                    let tx = connection
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                    let deletion_fence = PreviewDeletionFence::observe_tx(&tx, &scope)?;
                    let scope_read = crate::runtime_db::context_inputs::ContextDurableRead::new(
                        &tx,
                        &scope.agent_id,
                    )
                    .scope_read()?;
                    let actual_identity =
                        scope_read.facts().identity.clone().ok_or_else(|| {
                            PreviewAgentDeletingOrRetiredError {
                                scope: scope.clone(),
                                status: None,
                                deleting_in_progress: false,
                            }
                        })?;
                    if actual_identity.status != AgentRegistryStatus::Active
                        || actual_identity.incarnation != scope.identity_incarnation
                    {
                        return Err(PreviewAgentDeletingOrRetiredError {
                            scope: scope.clone(),
                            status: Some(actual_identity.status),
                            deleting_in_progress: false,
                        }
                        .into());
                    }
                    let capability_policy =
                        crate::runtime_db::AgentCanonicalRelationRepository::prepare_capability_policy_tx(
                            &tx,
                            &actual_identity,
                        )?;
                    let effective_state = scope_read
                        .facts()
                        .state
                        .clone()
                        .unwrap_or_else(|| Arc::new(AgentState::new(scope.agent_id.clone())));
                    let episode_scope =
                        crate::runtime_db::episode_snapshot::EpisodeMemoryLoadScope {
                            agent_id: scope.agent_id.clone(),
                            identity_incarnation: scope.identity_incarnation,
                        };
                    let episodes = crate::runtime_db::episode_snapshot::load_episode_memory_snapshot_in(
                        &tx,
                        &episode_scope,
                        time_reserved_config.recent_episode_candidates,
                        None,
                    )?
                    .require_current()?
                    .episodes
                    .into_iter()
                    .map(Arc::new)
                    .collect::<Vec<_>>();
                    let reader = CachedScopedEvidenceReader::new(
                        &tx,
                        scope.clone(),
                        &scope_read,
                        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                        None,
                    )?
                    .with_transcript_history_mode(TranscriptHistoryMode::FullColdWindow);
                    let records = crate::context::acquire_scoped_context_records(
                        &reader,
                        Arc::clone(&effective_state),
                        &message,
                        None,
                        &time_reserved_config,
                        crate::context::ContextHistoryPreparation::default(),
                        episodes,
                        crate::context::ContextAcquisitionReport::default(),
                        None,
                        None,
                    )?;
                    tx.commit()?;
                    Ok((
                        actual_identity,
                        effective_state,
                        capability_policy,
                        records,
                        deletion_fence,
                    ))
                })?;

            let identity_view =
                AgentIdentityView::from_record(&actual_identity, &config.default_agent_id);
            let workspace = crate::runtime::workspace::workspace_view_from_state(
                &effective_state,
                storage.data_dir().to_path_buf(),
            )?;
            let execution = crate::runtime::workspace::build_effective_execution(
                &storage,
                ExecutionScopeKind::AgentTurn,
                effective_state.execution_profile.clone(),
                workspace,
                &effective_state.attached_workspaces,
            )
            .snapshot();
            let loaded_agents_md = load_agents_md_for_agent(
                &identity.agent_id,
                config.user_home_dir.as_deref(),
                agent_home.as_path(),
                crate::runtime::workspace::workspace_anchor_for_state_ref(&effective_state),
            )?;
            let loaded_agent_memory = load_agent_memory(agent_home.as_path())?;
            let skill_visibility = skill_visibility(&identity_view);
            let workspace_skill_root = effective_state
                .active_workspace_entry
                .as_ref()
                .map(|entry| entry.execution_root.as_path());
            let skill_roots = effective_skill_root_registrations(
                skill_visibility,
                config.user_home_dir.as_deref(),
                &effective_state.id,
                agent_home.as_path(),
                workspace_skill_root,
            );
            let mut skills = {
                let mut skill_registry = self.inner.skills_registry.write().await;
                skill_registry.sync_effective_roots(skill_roots.clone())?;
                skills_runtime_view_from_catalog(
                    skill_registry.effective_catalog_for_roots(&skill_roots),
                    &skill_roots,
                    &effective_state.active_skills,
                )?
            };
            skills.agent_templates_catalog = discover_agent_templates_catalog(
                config.user_home_dir.as_deref(),
                agent_home.as_path(),
            );
            let durable = records.into_durable_inputs(
                std::borrow::Cow::Borrowed(&execution),
                crate::context::ContextSnapshotSkills::owned(&skills)?,
            );
            let snapshot = crate::context::observe_context_resources(
                durable,
                &crate::context::FilesystemContextResources {
                    data_dir: storage.data_dir(),
                    agent_home: agent_home.as_path(),
                },
                0,
            )?;
            drop(acquisition_timer);

            let model_catalog = RuntimeModelCatalog::from_config(&config);
            let model_ref = model_catalog
                .provider_chain(effective_state.model_override.as_ref())
                .into_iter()
                .next()
                .unwrap_or_else(|| {
                    crate::runtime::agent_model_state_for_catalog(
                        &model_catalog,
                        &self.runtime_context_config(),
                        &effective_state,
                    )
                    .effective_model
                });
            let static_provider = self
                .inner
                .static_provider
                .lock()
                .expect("static provider lock poisoned")
                .clone();
            let provider = static_provider
                .map(Ok)
                .unwrap_or_else(|| build_provider_from_config(&config))?;
            let apply_patch_surface =
                ApplyPatchSurface::for_model_route_ref(&model_ref.as_string());
            let registry = ToolRegistry::new(execution.execution_root.clone());
            let x_search_configured =
                crate::config::XSearchRuntimeConfig::from_app_config(&config)?.is_some();
            let advisory_decision_enabled = config.stored_config.decision.enabled.unwrap_or(false)
                && config
                    .stored_config
                    .decision
                    .tools
                    .as_ref()
                    .and_then(|tools| tools.enabled)
                    .unwrap_or(false);
            let available_tools = crate::tool::dispatch::filter_model_tool_specs_for_runtime_policy(
                registry.tool_specs_with_families_for_apply_patch_surface(apply_patch_surface)?,
                |family| {
                    capability_policy
                        .as_ref()
                        .is_none_or(|policy| policy.allows(family))
                },
                actual_identity.ownership != Some(crate::types::AgentOwnership::ParentSupervised),
                crate::tool::dispatch::has_callable_image_generation_route(
                    &crate::provider::resolved_model_availability(&config),
                ),
                x_search_configured,
                advisory_decision_enabled,
            );
            let prompt_tools = provider.prompt_tool_specs(&available_tools);
            let mcp_usage = self.mcp_prompt_usage(&identity.agent_id, &agent_home, &prompt_tools);
            let prompt = crate::prompt::build_effective_prompt_from_context_snapshot(
                &snapshot,
                &execution.execution_root,
                agent_home.as_path(),
                &identity_view,
                loaded_agents_md,
                loaded_agent_memory,
                &prompt_tools,
                crate::prompt::ToolPromptContext {
                    apply_patch_surface: Some(apply_patch_surface),
                },
                mcp_usage,
            )?
            // Keep host/debug previews identical to live turns: the media
            // defaults section follows the same GenerateImage/ViewImage visibility.
            .with_media_tool_defaults(&prompt_tools);

            #[cfg(test)]
            db.await_preview_before_return_checkpoint_for_tests().await;

            match deletion_fence.verify_before_return(db, false)? {
                PreviewDeletionVerdict::Valid => return Ok(prompt),
                PreviewDeletionVerdict::AgentDeletingOrRetired {
                    status,
                    deleting_in_progress,
                } => {
                    return Err(PreviewAgentDeletingOrRetiredError {
                        scope,
                        status,
                        deleting_in_progress,
                    }
                    .into());
                }
                PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => {
                    tracing::debug!(
                        agent_id = %scope.agent_id,
                        attempt = attempt + 1,
                        "retrying cold prompt preview after concurrent turn or evidence deletion"
                    );
                    tokio::task::yield_now().await;
                }
            }
        }

        Err(anyhow!(
            "prompt preview could not capture a stable view across concurrent turn deletions after three attempts"
        ))
    }

    fn agent_boundary_metadata_from_storage(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Result<Value> {
        let storage = self.agent_storage_read_only(&identity.agent_id)?;
        let state = storage
            .read_agent()?
            .unwrap_or_else(|| AgentState::new(identity.agent_id.clone()));
        let workspace = crate::runtime::workspace::workspace_view_from_state(
            &state,
            storage.data_dir().to_path_buf(),
        )?;
        let execution = crate::runtime::workspace::build_effective_execution(
            &storage,
            ExecutionScopeKind::AgentTurn,
            state.execution_profile.clone(),
            workspace,
            &state.attached_workspaces,
        );
        Ok(HostLocalBoundary::from_snapshot(&execution.snapshot()).audit_metadata())
    }
}

fn map_preview_agent_error(agent_id: &str, error: anyhow::Error) -> PublicAgentError {
    use crate::runtime_db::cached_scoped_evidence_reader::PreviewAgentDeletingOrRetiredError;

    if let Some(retired) = error.downcast_ref::<PreviewAgentDeletingOrRetiredError>() {
        if retired.deleting_in_progress || retired.status == Some(AgentRegistryStatus::Deleting) {
            return PublicAgentError::Deleting {
                agent_id: agent_id.to_owned(),
            };
        }
        if retired.status == Some(AgentRegistryStatus::Deleted) {
            return PublicAgentError::Deleted {
                agent_id: agent_id.to_owned(),
            };
        }
        if retired.status.is_none() {
            return PublicAgentError::NotFound {
                agent_id: agent_id.to_owned(),
            };
        }
    }
    PublicAgentError::Runtime(error)
}
