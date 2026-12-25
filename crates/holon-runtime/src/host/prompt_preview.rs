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
            .map_err(PublicAgentError::Runtime)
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
        let storage = self.agent_storage_read_only(&identity.agent_id)?;
        let state = storage
            .read_agent()?
            .unwrap_or_else(|| AgentState::new(identity.agent_id.clone()));
        let identity_view =
            AgentIdentityView::from_record(identity, &self.config().default_agent_id);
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
        )
        .snapshot();
        let agent_home = self.agent_data_dir(&identity.agent_id);
        let config = self.config();
        let loaded_agents_md = load_agents_md_for_agent(
            &identity.agent_id,
            config.user_home_dir.as_deref(),
            agent_home.as_path(),
            crate::runtime::workspace::workspace_anchor_for_state_ref(&state),
        )?;
        let loaded_agent_memory = load_agent_memory(agent_home.as_path())?;
        let skill_visibility = skill_visibility(&identity_view);
        let workspace_skill_root = state
            .active_workspace_entry
            .as_ref()
            .map(|entry| entry.execution_root.as_path());
        let skill_roots = effective_skill_root_registrations(
            skill_visibility,
            config.user_home_dir.as_deref(),
            &state.id,
            agent_home.as_path(),
            workspace_skill_root,
        );
        let mut skill_registry = self.inner.skills_registry.write().await;
        skill_registry.sync_effective_roots(skill_roots.clone())?;
        let mut skills = skills_runtime_view_from_catalog(
            skill_registry.effective_catalog_for_roots(&skill_roots),
            &skill_roots,
            &state.active_skills,
        )?;
        skills.agent_templates_catalog =
            discover_agent_templates_catalog(config.user_home_dir.as_deref(), agent_home.as_path());
        let model_catalog = RuntimeModelCatalog::from_config(&config);
        let model_ref = model_catalog
            .provider_chain(state.model_override.as_ref())
            .into_iter()
            .next()
            .unwrap_or_else(|| {
                crate::runtime::agent_model_state_for_catalog(
                    &model_catalog,
                    &self.runtime_context_config(),
                    &state,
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
        let apply_patch_surface = ApplyPatchSurface::for_model_route_ref(&model_ref.as_string());
        let registry = ToolRegistry::new(execution.execution_root.clone());
        let capability_policy = self
            .runtime_db()
            .agent_canonical_relations()
            .latest(&identity.agent_id)?
            .and_then(|relations| relations.capability_policy);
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
            identity.ownership != Some(crate::types::AgentOwnership::ParentSupervised),
            config.image_generation_model.is_some(),
            x_search_configured,
            advisory_decision_enabled,
        );
        let prompt_tools = provider.prompt_tool_specs(&available_tools);
        let mut context_config = self.runtime_context_config();
        if let Some(budget) = budget_override {
            context_config.prompt_budget_estimated_tokens = budget;
        }
        let mcp_usage = self.mcp_prompt_usage(&identity.agent_id, &agent_home, &prompt_tools);
        crate::prompt::build_effective_prompt_with_tool_prompt_context(
            &storage,
            &state,
            &execution,
            &message,
            &context_config,
            &execution.execution_root,
            agent_home.as_path(),
            &identity_view,
            loaded_agents_md,
            loaded_agent_memory,
            &skills,
            &prompt_tools,
            crate::prompt::ToolPromptContext {
                apply_patch_surface: Some(apply_patch_surface),
            },
            mcp_usage,
            None,
        )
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
