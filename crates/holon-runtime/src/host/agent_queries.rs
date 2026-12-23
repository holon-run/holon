use super::*;
use crate::types::AgentLifecycleAttachment;

#[derive(Debug, Clone)]
pub struct AgentSkillDiscoveryContext {
    pub visibility: crate::skills::SkillVisibility,
    pub user_home: Option<PathBuf>,
    pub workspace_anchor: Option<PathBuf>,
}

/// Pure evaluation of persistent-independent eligibility from pre-fetched
/// canonical `LifecycleAttachment` and `Durability` axes (falling back to
/// legacy `ownership()` / `durability` when canonical rows are absent).
pub(crate) fn is_persistent_independent_from_axes(
    identity: &AgentIdentityRecord,
    attachment: Option<AgentLifecycleAttachment>,
    durability: Option<AgentCanonicalDurability>,
) -> bool {
    let attachment = attachment.unwrap_or_else(|| match identity.ownership() {
        AgentOwnership::SelfOwned => AgentLifecycleAttachment::Independent,
        AgentOwnership::ParentSupervised => AgentLifecycleAttachment::SupervisionAttached,
    });
    if attachment != AgentLifecycleAttachment::Independent {
        return false;
    }
    let durability = durability.unwrap_or_else(|| match identity.durability {
        Some(AgentDurability::Ephemeral) => AgentCanonicalDurability::Ephemeral,
        Some(AgentDurability::Persistent) | None => AgentCanonicalDurability::Persistent,
    });
    durability != AgentCanonicalDurability::Ephemeral
}

/// Shared canonical check for persistent independent agents (#5183):
/// fetches only `LifecycleAttachment` and `Durability` in one SQLite query,
/// with legacy `ownership()` / `durability` fallback when canonical rows are absent.
pub(crate) fn is_persistent_independent_identity(
    runtime_db: Option<&crate::runtime_db::RuntimeDb>,
    identity: &AgentIdentityRecord,
) -> Result<bool> {
    let (attachment, durability) = match runtime_db {
        Some(db) => db
            .agent_canonical_relations()
            .latest_attachment_and_durability(&identity.agent_id)?,
        None => (None, None),
    };
    Ok(is_persistent_independent_from_axes(
        identity, attachment, durability,
    ))
}

impl RuntimeHost {
    pub(super) fn active_agent_identity(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentIdentityRecord, PublicAgentError> {
        let Some(identity) = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
        else {
            self.runtime_db()
                .agent_identities()
                .reject_unowned_direct_access(agent_id)
                .map_err(PublicAgentError::Runtime)?;
            return Err(PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            });
        };
        if identity.incarnation == 0 {
            return Err(PublicAgentError::Runtime(anyhow!(
                "agent_ownership_inconsistent: agent {agent_id} has a nonpositive identity incarnation"
            )));
        }
        match identity.status {
            AgentRegistryStatus::Active => Ok(identity),
            AgentRegistryStatus::Deleting => Err(PublicAgentError::Deleting {
                agent_id: agent_id.to_string(),
            }),
            AgentRegistryStatus::Deleted => Err(PublicAgentError::Deleted {
                agent_id: agent_id.to_string(),
            }),
        }
    }

    pub(super) async fn active_agent_identity_async(
        &self,
        agent_id: &str,
    ) -> Result<AgentIdentityRecord> {
        let host = self.clone();
        let agent_id = agent_id.to_string();
        spawn_blocking(move || {
            host.active_agent_identity(&agent_id)
                .map_err(|error| match error {
                    PublicAgentError::Runtime(error) => error,
                    error => anyhow::Error::from(error),
                })
        })
        .await?
    }

    /// Resource reads share the authenticated operator read surface's target
    /// policy, without acquiring runtime state or opening an AgentHome.
    pub fn local_agent_resource_identity(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentIdentityRecord, PublicAgentError> {
        self.active_agent_identity(agent_id)
    }

    /// Whether this identity is a persistent independent agent according to
    /// canonical `LifecycleAttachment` and `Durability` (falling back to
    /// legacy `ownership` / `durability` when canonical rows are absent).
    ///
    /// Replaces legacy `AgentVisibility::Public` gates across host queries,
    /// indexing, and default-agent fallback (#5183).
    pub(crate) fn is_persistent_independent_agent(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Result<bool> {
        is_persistent_independent_identity(Some(self.runtime_db()), identity)
    }

    pub(super) fn public_agent_identity(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentIdentityRecord, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        if !self
            .is_persistent_independent_agent(&identity)
            .map_err(PublicAgentError::Runtime)?
        {
            return Err(PublicAgentError::Private {
                agent_id: agent_id.to_string(),
            });
        }
        Ok(identity)
    }

    pub(super) fn public_activation_error(error: anyhow::Error) -> PublicAgentError {
        if error.downcast_ref::<RuntimeAdmissionClosed>().is_some() {
            PublicAgentError::ShuttingDown
        } else {
            PublicAgentError::Runtime(error)
        }
    }

    pub fn operator_agent_read_storage(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AppStorage, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        self.agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)
    }

    /// Fixture inspection only: observes entry presence without activation or filtering.
    #[doc(hidden)]
    pub async fn has_runtime_entry_for_fixture(&self, agent_id: &str) -> bool {
        self.inner
            .runtimes
            .read()
            .await
            .agents
            .contains_key(agent_id)
    }

    pub async fn try_get_loaded_runtime(&self, agent_id: &str) -> Option<RuntimeHandle> {
        let registry = self.inner.runtimes.read().await;
        registry
            .agents
            .get(agent_id)
            .filter(|entry| entry.accepts_host_access())
            .map(|entry| entry.runtime.clone())
    }

    pub(crate) async fn try_get_loaded_runtime_scoped(
        &self,
        agent_id: &str,
        db: &RuntimeDb,
    ) -> Result<Option<RuntimeHandle>> {
        let runtime = {
            let registry = db.wait_for_memory_lock(self.inner.runtimes.read()).await?;
            registry
                .agents
                .get(agent_id)
                .filter(|entry| entry.accepts_host_access())
                .map(|entry| entry.runtime.clone())
        };
        db.check_read_scope()?;
        Ok(runtime)
    }

    pub async fn try_get_operator_loaded_runtime(
        &self,
        agent_id: &str,
    ) -> std::result::Result<Option<RuntimeHandle>, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        Ok(self.try_get_loaded_runtime(agent_id).await)
    }

    pub async fn operator_agent_skills_view(
        &self,
        agent_id: &str,
    ) -> std::result::Result<crate::types::SkillsRuntimeView, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let identity_view =
            AgentIdentityView::from_record(&identity, &self.config().default_agent_id);
        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let state = storage
            .read_agent()
            .map_err(PublicAgentError::Runtime)?
            .unwrap_or_else(|| AgentState::new(agent_id));
        self.operator_agent_skills_view_for_state(&identity_view, &state)
            .await
            .map_err(PublicAgentError::Runtime)
    }

    pub fn operator_agent_skill_discovery_context(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentSkillDiscoveryContext, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let identity_view =
            AgentIdentityView::from_record(&identity, &self.config().default_agent_id);
        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let state = storage
            .read_agent()
            .map_err(PublicAgentError::Runtime)?
            .unwrap_or_else(|| AgentState::new(agent_id));
        Ok(AgentSkillDiscoveryContext {
            visibility: skill_visibility(&identity_view),
            user_home: self.config().user_home_dir.clone(),
            workspace_anchor: state
                .active_workspace_entry
                .map(|entry| entry.execution_root),
        })
    }

    pub(super) async fn operator_agent_skills_view_for_state(
        &self,
        identity: &AgentIdentityView,
        state: &AgentState,
    ) -> Result<crate::types::SkillsRuntimeView> {
        anyhow::ensure!(
            state.id == identity.agent_id,
            "skills State differs from captured identity"
        );
        let agent_id = state.id.as_str();
        let agent_home = self.agent_data_dir(agent_id);
        let workspace_skill_root = state
            .active_workspace_entry
            .as_ref()
            .map(|entry| entry.execution_root.as_path());
        let config = self.config();
        let skill_roots = effective_skill_root_registrations(
            skill_visibility(identity),
            config.user_home_dir.as_deref(),
            agent_id,
            &agent_home,
            workspace_skill_root,
        );
        let mut registry = self.inner.skills_registry.write().await;
        registry.sync_effective_roots(skill_roots.clone())?;
        let mut skills = skills_runtime_view_from_catalog(
            registry.effective_catalog_for_roots(&skill_roots),
            &skill_roots,
            &state.active_skills,
        )?;
        skills.agent_templates_catalog =
            discover_agent_templates_catalog(config.user_home_dir.as_deref(), &agent_home);
        Ok(skills)
    }

    pub async fn search_memory_read_only(
        &self,
        query: &str,
        limit: usize,
        include_all_workspaces: bool,
        agent_ids: &[String],
        source_kinds: &[String],
    ) -> Result<crate::memory::MemorySearchQueryResult> {
        let default_agent_id = self.config().default_agent_id.clone();
        let storage = self.agent_storage_read_only(&default_agent_id)?;
        let active_workspace_id = storage
            .read_agent()?
            .and_then(|agent| agent.active_workspace_entry)
            .map(|entry| entry.workspace_id);
        for agent_id in agent_ids {
            self.public_agent_identity(agent_id)
                .map_err(anyhow::Error::new)?;
        }
        let query = query.to_string();
        let agent_ids = agent_ids.to_vec();
        let source_kinds = source_kinds.to_vec();
        tokio::task::spawn_blocking(move || {
            crate::memory::search_memory_query_for_agent_storages(
                &storage,
                &query,
                limit,
                active_workspace_id.as_deref(),
                include_all_workspaces,
                &agent_ids,
                &source_kinds,
                &[],
            )
        })
        .await?
    }

    pub async fn get_memory_read_only(
        &self,
        source_ref: &str,
        max_chars: Option<usize>,
        agent_id: Option<&str>,
    ) -> std::result::Result<Option<crate::memory::MemoryGetResult>, PublicAgentError> {
        let storage = match agent_id {
            Some(agent_id) => self.operator_agent_read_storage(agent_id)?,
            None => self
                .agent_storage_read_only(&self.config().default_agent_id)
                .map_err(PublicAgentError::Runtime)?,
        };
        let active_workspace_id = storage
            .read_agent()
            .map_err(PublicAgentError::Runtime)?
            .and_then(|agent| agent.active_workspace_entry)
            .map(|entry| entry.workspace_id);
        let source_ref = source_ref.to_string();
        tokio::task::spawn_blocking(move || {
            crate::memory::get_memory(
                &storage,
                &source_ref,
                max_chars,
                active_workspace_id.as_deref(),
            )
        })
        .await
        .map_err(|error| PublicAgentError::Runtime(error.into()))?
        .map_err(PublicAgentError::Runtime)
    }

    pub fn public_agent_scheduler_repair_inspection(
        &self,
        agent_id: &str,
    ) -> std::result::Result<SchedulerRepairInspection, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let active_waits = storage
            .raw_active_wait_conditions_for_agent(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let mut wake_only_queue_entries = Vec::new();
        for entry in storage
            .latest_queue_entries()
            .map_err(PublicAgentError::Runtime)?
        {
            if entry.agent_id != agent_id
                || !matches!(
                    entry.status,
                    QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                )
            {
                continue;
            }
            if storage
                .read_message_by_id(&entry.message_id)
                .map_err(PublicAgentError::Runtime)?
                .as_ref()
                .is_some_and(crate::runtime::is_wake_only_message)
            {
                wake_only_queue_entries.push(entry);
            }
        }
        Ok(SchedulerRepairInspection {
            source_revision_drifts: self
                .runtime_db()
                .source_revision_drifts(agent_id)
                .map_err(PublicAgentError::Runtime)?,
            source_revision_repair_blocks: self
                .runtime_db()
                .source_revision_repair_assessments(agent_id)
                .map_err(PublicAgentError::Runtime)?,
            agent_id: agent_id.to_string(),
            active_waits,
            wake_only_queue_entries,
        })
    }

    pub fn public_agent_worktree_summary(
        &self,
        agent_id: &str,
    ) -> std::result::Result<String, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let tasks = storage
            .latest_all_task_records(usize::MAX)
            .map_err(PublicAgentError::Runtime)?;
        let messages = storage
            .read_recent_messages(200)
            .map_err(PublicAgentError::Runtime)?;
        Ok(crate::runtime::format_worktree_task_summary(
            &tasks, &messages,
        ))
    }

    pub async fn local_agent_summary(
        &self,
        agent_id: &str,
    ) -> std::result::Result<crate::runtime::OwnedAgentSummaryRead, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        if let Some(runtime) = self.try_get_loaded_runtime(agent_id).await {
            return runtime
                .agent_summary()
                .await
                .map_err(PublicAgentError::Runtime);
        }
        // Storage-backed fallback: build AgentSummary without activating runtime.
        let identity = self.active_agent_identity(agent_id)?;
        let cold = self
            .acquire_cold_summary(&identity)
            .await
            .map_err(PublicAgentError::Runtime)?;
        let cold_summary::HeldColdSummary {
            identity,
            mut state,
            read,
            empty_projection,
            scheduling: scheduling_material,
            metadata,
            notifications,
            triggers,
        } = cold;
        if read.is_none() {
            state.status = AgentStatus::Stopped;
        }
        let agent_state = state;
        let closure_projection = read
            .as_ref()
            .map(|read| &read.projection)
            .or(empty_projection.as_ref())
            .context("cold Summary projection absent")
            .map_err(PublicAgentError::Runtime)?;
        let scheduling_posture = if let Some(read) = &read {
            read.posture.clone()
        } else {
            crate::storage::derive_agent_posture(
                &agent_state,
                false,
                &crate::work_item_scheduling::WorkQueueReadModel::default(),
                &[],
            )
            .map_err(PublicAgentError::Runtime)?
        };
        let closure =
            RuntimeHandle::closure_decision_from_projection(&agent_state, closure_projection, None)
                .map_err(PublicAgentError::Runtime)?;
        let identity_view =
            AgentIdentityView::from_owned_record(identity, &self.config().default_agent_id);
        let model = crate::runtime::try_agent_model_state_for_catalog(
            &self.inner.registry.model_catalog(),
            &self.runtime_context_config(),
            &agent_state,
        )
        .map_err(PublicAgentError::Runtime)?;
        let token_usage = AgentTokenUsageSummary {
            total: TokenUsage::new(
                agent_state.total_input_tokens,
                agent_state.total_output_tokens,
            ),
            total_model_rounds: agent_state.total_model_rounds,
            last_turn: agent_state.last_turn_token_usage.clone(),
        };
        let execution = if let Some(entry) = agent_state.active_workspace_entry.as_ref() {
            ExecutionSnapshot {
                profile: ExecutionProfile::default(),
                policy: ExecutionProfile::default().policy_snapshot(),
                attached_workspaces: Vec::new(),
                workspace_id: Some(entry.workspace_id.clone()),
                workspace_anchor: entry.workspace_anchor.clone(),
                execution_root: entry.execution_root.clone(),
                cwd: entry.cwd.clone(),
                execution_root_id: Some(entry.execution_root_id.clone()),
                projection_kind: Some(entry.projection_kind),
                access_mode: Some(entry.access_mode),
                worktree_root: None,
                execution_roots: Vec::new(),
            }
        } else {
            ExecutionSnapshot {
                profile: ExecutionProfile::default(),
                policy: ExecutionProfile::default().policy_snapshot(),
                attached_workspaces: Vec::new(),
                workspace_id: None,
                workspace_anchor: PathBuf::new(),
                execution_root: PathBuf::new(),
                cwd: PathBuf::new(),
                execution_root_id: None,
                projection_kind: None,
                access_mode: None,
                worktree_root: None,
                execution_roots: Vec::new(),
            }
        };
        let active_wait_conditions = read
            .as_ref()
            .map(|read| read.active_waits.as_slice())
            .unwrap_or(&[])
            .iter()
            .cloned()
            .map(WaitConditionSummary::from)
            .collect::<Vec<_>>();
        let active_external_triggers = triggers;
        let active_task_count = closure_projection.active_tasks.len();
        let recent_operator_notifications = notifications;
        let recent_brief_count = metadata.recent_brief_count;
        let recent_event_count = metadata.recent_event_count;
        // Primary facts are frozen before waiting on another agent.
        let active_children = self
            .child_agent_summaries(agent_id)
            .await
            .map_err(PublicAgentError::Runtime)?;
        let skills = self
            .operator_agent_skills_view_for_state(&identity_view, &agent_state)
            .await
            .map_err(PublicAgentError::Runtime)?;
        let loaded_agents_md = LoadedAgentsMdView::default();
        let lifecycle = self
            .cold_lifecycle_hint(
                agent_id,
                identity_view.incarnation,
                agent_state.status.clone(),
            )
            .await;
        let summary = AgentSummary {
            identity: identity_view,
            lifecycle,
            agent: agent_state,
            scheduling_posture,
            active_task_count,
            model,
            token_usage,
            closure,
            execution,
            active_workspace_occupancy: None,
            loaded_agents_md,
            skills,
            active_children,
            active_wait_conditions,
            active_external_triggers,
            recent_operator_notifications,
            recent_brief_count,
            recent_event_count,
            // A cold summary has no active turn-local cooldown wait.
            provider_cooldown_wait: None,
        };
        Ok(crate::runtime::OwnedAgentSummaryRead::new(
            summary,
            scheduling_material,
        ))
    }

    pub async fn local_agent_lightweight_projection(
        &self,
        agent_id: &str,
    ) -> std::result::Result<LightweightAgentStateProjection, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        if let Some(runtime) = self.try_get_loaded_runtime(agent_id).await {
            return runtime
                .lightweight_agent_state_projection()
                .await
                .map_err(PublicAgentError::Runtime);
        }

        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let cold_scheduling::HeldColdSchedulingRead {
            identity,
            state,
            triggers,
            material: scheduling_material,
            reservations,
            observation,
            ..
        } = self
            .acquire_cold_scheduling_query(&identity, 0)
            .await
            .map_err(PublicAgentError::Runtime)?;
        let mut agent = state.unwrap_or_else(|| stopped_unloaded_agent(agent_id));
        if !agent.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(agent_id, &agent);
            let request = self
                .runtime_db()
                .acp_model_request(agent_id, identity.incarnation)
                .await
                .map_err(PublicAgentError::Runtime)?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            crate::runtime::acp_model::project_model(
                &mut agent,
                &self.config().stored_config.runtime.acp,
                request,
                None,
                cached_choices,
            );
        }
        let work_queue = self
            .cold_state_work_queue_with_observed_scheduling(&storage, &agent, &triggers)
            .map_err(PublicAgentError::Runtime)?;
        drop(triggers);
        let scheduling_posture = storage
            .agent_posture_projection_with_work_queue(&agent, &work_queue)
            .map_err(PublicAgentError::Runtime)?;
        let closure_projection = self
            .cold_scheduler_with_shared_scheduling(
                &storage,
                &agent,
                &work_queue,
                &scheduling_material,
            )
            .map_err(PublicAgentError::Runtime)?;
        let closure =
            RuntimeHandle::closure_decision_from_projection(&agent, &closure_projection, None)
                .map_err(PublicAgentError::Runtime)?;
        let active_task_count = storage
            .active_task_count_for_agent(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let model = crate::runtime::try_agent_model_state_for_catalog(
            &self.inner.registry.model_catalog(),
            &self.runtime_context_config(),
            &agent,
        )
        .map_err(PublicAgentError::Runtime)?;

        if let Some(observation) = observation {
            observation.check().map_err(PublicAgentError::Runtime)?;
        }
        drop(reservations);
        let identity_status = identity.status;
        Ok(LightweightAgentStateProjection {
            identity: AgentIdentityView::from_owned_record(
                identity,
                &self.config().default_agent_id,
            ),
            scheduling_posture,
            active_task_count,
            lifecycle: AgentLifecycleHint::from_identity_and_status(
                agent_id,
                identity_status,
                agent.status.clone(),
            ),
            agent,
            model,
            closure,
            work_queue,
        })
    }

    /// Read the target's bindings without activating it or inspecting Git.
    pub async fn agent_workspace_bindings(
        &self,
        agent_id: &str,
    ) -> std::result::Result<(Vec<WorkspaceEntry>, Option<String>), PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let db = self.runtime_db();
        let state = match self.try_get_loaded_runtime(agent_id).await {
            Some(runtime) => runtime
                .agent_state()
                .await
                .map_err(PublicAgentError::Runtime)?,
            None => db
                .agent_states()
                .latest_for_incarnation(agent_id, identity.incarnation)
                .map_err(PublicAgentError::Runtime)?
                .unwrap_or_else(|| stopped_unloaded_agent(agent_id)),
        };
        let entries = db
            .agent_workspace_registry_entries(&state)
            .map_err(PublicAgentError::Runtime)?;
        let active_id = state.active_workspace_entry.map(|entry| entry.workspace_id);
        Ok((entries, active_id))
    }

    /// Model-only read: never builds a full/compact summary, never activates a
    /// runtime, and for unloaded agents reads only the persisted model
    /// material through the same shared resolver as the cold summary path.
    pub async fn local_agent_model(
        &self,
        agent_id: &str,
    ) -> std::result::Result<crate::types::AgentModelState, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        if let Some(runtime) = self.try_get_loaded_runtime(agent_id).await {
            return runtime
                .agent_model_state()
                .await
                .map_err(PublicAgentError::Runtime);
        }

        let identity = self.active_agent_identity(agent_id)?;
        let state = self
            .runtime_db()
            .agent_states()
            .latest_for_incarnation(agent_id, identity.incarnation)
            .map_err(PublicAgentError::Runtime)?
            .unwrap_or_else(|| stopped_unloaded_agent(agent_id));
        crate::runtime::try_agent_model_state_for_catalog(
            &self.inner.registry.model_catalog(),
            &self.runtime_context_config(),
            &state,
        )
        .map_err(PublicAgentError::Runtime)
    }

    pub async fn get_public_agent(
        &self,
        agent_id: &str,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        self.public_agent_identity(agent_id)?;
        let runtime = self
            .activate_agent(agent_id, RuntimeActivationReason::OperatorControl)
            .await
            .map_err(Self::public_activation_error)?;
        let incarnation = runtime.instance_incarnation();
        self.await_bootstrap_isolating_local_failure(&runtime, agent_id, incarnation)
            .await
            .map_err(PublicAgentError::Runtime)?;
        Ok(runtime)
    }

    /// Check the active identity's canonical policy without bootstrapping a cold target.
    pub async fn operator_agent_allows_external_trigger(
        &self,
        agent_id: &str,
    ) -> std::result::Result<bool, PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let db = self.runtime_db().clone();
        let policy = spawn_blocking(move || {
            db.agent_canonical_relations()
                .prepare_capability_policy(&identity)
        })
        .await
        .map_err(|error| PublicAgentError::Runtime(error.into()))?
        .map_err(PublicAgentError::Runtime)?;
        Ok(policy.is_none_or(|policy| {
            policy.allows(crate::types::AgentCapabilityFamily::ExternalTrigger)
        }))
    }

    pub async fn get_operator_agent(
        &self,
        agent_id: &str,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        let runtime = self
            .activate_agent(agent_id, RuntimeActivationReason::OperatorControl)
            .await
            .map_err(Self::public_activation_error)?;
        let incarnation = runtime.instance_incarnation();
        self.await_bootstrap_isolating_local_failure(&runtime, agent_id, incarnation)
            .await
            .map_err(PublicAgentError::Runtime)?;
        Ok(runtime)
    }

    /// Confirms fallback without activating a cold runtime or claiming work.
    pub async fn confirm_operator_agent_home_recovery(
        &self,
        agent_id: &str,
        operator: String,
    ) -> std::result::Result<&'static str, PublicAgentError> {
        let gate = self.cold_activation_gate(agent_id);
        let _activation = gate.lock().await;
        let identity = self.active_agent_identity(agent_id)?;
        if let Some(runtime) = self.try_get_loaded_runtime(agent_id).await {
            return runtime
                .confirm_agent_home_recovery(operator)
                .await
                .map_err(PublicAgentError::Runtime);
        }
        let db = self.runtime_db();
        let state = db
            .agent_states()
            .latest_for_incarnation(agent_id, identity.incarnation)
            .map_err(PublicAgentError::Runtime)?;
        let Some(state) = state else {
            return Ok("projection_recovery_not_paused");
        };
        db.confirm_projection_recovery(
            &state,
            identity.incarnation,
            &self.agent_data_dir(agent_id),
            &operator,
        )
        .map(|(status, _)| status)
        .map_err(PublicAgentError::Runtime)
    }

    pub(crate) fn acp_model_cache_key_for_state(
        &self,
        agent_id: &str,
        state: &AgentState,
    ) -> Option<crate::runtime::acp_model::AcpModelCacheKey> {
        let agent_home = self.agent_data_dir(agent_id);
        let (root, access) = crate::runtime::acp_model::state_execution_root_and_access(
            state,
            Some(agent_home.as_path()),
        );
        crate::runtime::acp_model::resolve_acp_model_cache_key(
            &state.execution_driver,
            &self.config().stored_config.runtime.acp,
            root,
            access,
        )
    }

    pub async fn set_operator_acp_model_request(
        &self,
        agent_id: &str,
        model_id: Option<String>,
    ) -> std::result::Result<bool, PublicAgentError> {
        let patch = crate::runtime::acp_model::AcpModelRequestPatch {
            model: match model_id {
                Some(id) => crate::runtime::acp_model::AcpModelFieldUpdate::Set(id),
                None => crate::runtime::acp_model::AcpModelFieldUpdate::Clear,
            },
            thinking_level: crate::runtime::acp_model::AcpModelFieldUpdate::Keep,
        };
        self.set_operator_acp_model_request_patch(agent_id, patch)
            .await
            .map_err(|err| {
                match err {
                crate::runtime::acp_model::AcpModelRequestUpdateError::Access(access) => access,
                crate::runtime::acp_model::AcpModelRequestUpdateError::NotAcpAgent => {
                    return PublicAgentError::Runtime(anyhow!(
                        "model requests are only supported for ACP agents"
                    ));
                }
                crate::runtime::acp_model::AcpModelRequestUpdateError::UnsupportedThinkingLevel {
                    message,
                } => PublicAgentError::Runtime(anyhow!("{message}")),
            }
            })
    }

    pub async fn set_operator_acp_model_request_patch(
        &self,
        agent_id: &str,
        patch: crate::runtime::acp_model::AcpModelRequestPatch,
    ) -> std::result::Result<bool, crate::runtime::acp_model::AcpModelRequestUpdateError> {
        use crate::runtime::acp_model::{
            thinking_level_supported_by_choices, AcpModelFieldUpdate, AcpModelRequestUpdateError,
        };
        let identity = self
            .active_agent_identity(agent_id)
            .map_err(AcpModelRequestUpdateError::Access)?;
        let state = self
            .runtime_db()
            .agent_states()
            .latest(&identity.agent_id)
            .map_err(|err| AcpModelRequestUpdateError::Access(PublicAgentError::Runtime(err)))?;
        let Some(state) = state.filter(|state| !state.execution_driver.is_native()) else {
            return Ok(false);
        };
        let loaded_runtime = self.try_get_loaded_runtime(&identity.agent_id).await;
        let cache_key = self.acp_model_cache_key_for_state(&identity.agent_id, &state);
        let cached = cache_key
            .as_ref()
            .and_then(|key| self.acp_model_cache().get(key));
        let known_choices_for_model = |model_id: &str| {
            loaded_runtime
                .as_ref()
                .and_then(|runtime| runtime.live_acp_thinking_choices_for_model(model_id))
                .or_else(|| {
                    cached
                        .as_ref()
                        .and_then(|c| c.thinking.entry_for_model(model_id))
                        .map(|entry| entry.choices.clone())
                })
        };

        if let AcpModelFieldUpdate::Set(requested_level) = &patch.thinking_level {
            let acp_config = &self.config().stored_config.runtime.acp;
            let profile_model = state
                .execution_driver
                .harness_profile
                .as_deref()
                .or(acp_config.default_harness_profile.as_deref())
                .and_then(|name| acp_config.profile(name))
                .and_then(|profile| profile.model.clone());
            let live_current_model = loaded_runtime
                .as_ref()
                .and_then(|runtime| runtime.live_acp_current_model());
            let last_confirmed_model = state
                .acp_session_state
                .as_ref()
                .and_then(|session| session.current_model.clone());
            let target_model = match &patch.model {
                AcpModelFieldUpdate::Set(model_id) => Some(model_id.clone()),
                AcpModelFieldUpdate::Clear => profile_model
                    .or(live_current_model)
                    .or(last_confirmed_model),
                AcpModelFieldUpdate::Keep => {
                    let existing = self
                        .runtime_db()
                        .acp_model_request(&identity.agent_id, identity.incarnation)
                        .await
                        .map_err(|err| {
                            AcpModelRequestUpdateError::Access(PublicAgentError::Runtime(err))
                        })?;
                    existing
                        .resolve_model(profile_model)
                        .model
                        .or(live_current_model)
                        .or(last_confirmed_model)
                }
            };
            if let Some(target_model) = target_model.as_deref() {
                if let Some(choices) = known_choices_for_model(target_model) {
                    if !thinking_level_supported_by_choices(requested_level, &choices) {
                        let message = if choices.is_empty() {
                            format!(
                                "model `{target_model}` does not support configurable thinking levels"
                            )
                        } else {
                            let supported = choices
                                .iter()
                                .map(|choice| format!("`{}`", choice.value))
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!(
                                "thinking_level `{requested_level}` is not supported for model `{target_model}`; supported values: {supported}"
                            )
                        };
                        return Err(AcpModelRequestUpdateError::UnsupportedThinkingLevel {
                            message,
                        });
                    }
                }
            }
        }

        let known_thinking_choices_for_target_model = match (&patch.model, &patch.thinking_level) {
            (AcpModelFieldUpdate::Set(target_model), AcpModelFieldUpdate::Keep) => {
                known_choices_for_model(target_model)
            }
            _ => None,
        };
        self.runtime_db()
            .update_acp_model_request(identity, patch, known_thinking_choices_for_target_model)
            .await
            .map_err(|err| AcpModelRequestUpdateError::Access(PublicAgentError::Runtime(err)))
    }

    pub async fn refresh_operator_acp_model_choices(
        &self,
        agent_id: &str,
    ) -> std::result::Result<
        crate::runtime::acp_model::AcpModelRefreshOutcome,
        crate::runtime::acp_model::AcpModelRefreshError,
    > {
        self.refresh_operator_acp_model_choices_with_timeout(
            agent_id,
            crate::runtime::acp_model::ACP_MODEL_REFRESH_TIMEOUT,
        )
        .await
    }

    pub async fn refresh_operator_acp_model_choices_with_timeout(
        &self,
        agent_id: &str,
        timeout: std::time::Duration,
    ) -> std::result::Result<
        crate::runtime::acp_model::AcpModelRefreshOutcome,
        crate::runtime::acp_model::AcpModelRefreshError,
    > {
        use crate::runtime::acp_model::{AcpModelRefreshError, AcpModelRefreshOutcome};
        let identity = self
            .active_agent_identity(agent_id)
            .map_err(|err| match err {
                PublicAgentError::NotFound { agent_id } => {
                    AcpModelRefreshError::NotFound { agent_id }
                }
                other => AcpModelRefreshError::Runtime(other.to_string()),
            })?;
        let state = self
            .runtime_db()
            .agent_states()
            .latest(&identity.agent_id)
            .map_err(|err| AcpModelRefreshError::Runtime(err.to_string()))?
            .ok_or_else(|| AcpModelRefreshError::NotFound {
                agent_id: identity.agent_id.clone(),
            })?;
        if state.execution_driver.is_native() {
            return Err(AcpModelRefreshError::NotAcpAgent {
                agent_id: identity.agent_id,
            });
        }
        let acp_config = self.config().stored_config.runtime.acp.clone();
        let profile_name = state
            .execution_driver
            .harness_profile
            .clone()
            .or_else(|| acp_config.default_harness_profile.clone())
            .ok_or_else(|| AcpModelRefreshError::ProbeFailed {
                message: "ACP agent has no configured harness profile".to_string(),
            })?;
        let binding = crate::runtime::AcpDriverBinding {
            profile: profile_name.clone(),
            role: state.execution_driver.role.clone(),
        };
        let storage = self
            .agent_storage_read_only(&identity.agent_id)
            .map_err(|err| AcpModelRefreshError::Runtime(err.to_string()))?;
        let workspace = crate::runtime::workspace::workspace_view_from_state(
            &state,
            storage.data_dir().to_path_buf(),
        )
        .map_err(|err| AcpModelRefreshError::Runtime(err.to_string()))?;
        let execution = crate::runtime::workspace::build_effective_execution(
            &storage,
            crate::system::ExecutionScopeKind::AgentTurn,
            state.execution_profile.clone(),
            workspace,
            &state.attached_workspaces,
        );
        let cache_key = crate::runtime::acp_model::resolve_acp_model_cache_key(
            &state.execution_driver,
            &acp_config,
            Some(execution.workspace.execution_root()),
            execution.workspace.access_mode(),
        )
        .ok_or_else(|| AcpModelRefreshError::ProbeFailed {
            message: format!("unknown or invalid ACP harness profile `{profile_name}`"),
        })?;
        let model_cache = self.acp_model_cache().clone();
        let probe_key = cache_key.clone();
        let refreshed = self
            .inner
            .acp_model_refresh
            .run_single_flight(cache_key.clone(), move |cancel| async move {
                match crate::runtime::probe_acp_profile_models(
                    &acp_config,
                    &binding,
                    &execution,
                    cancel,
                    timeout,
                )
                .await?
                {
                    crate::runtime::acp_model::AcpModelProbeObservation::Advertised(probe) => {
                        let models = probe.models.clone();
                        let thinking_choices = probe.thinking_choices.clone();
                        model_cache.save_refresh(probe_key, probe)?;
                        Ok(crate::runtime::acp_model::RefreshFlightChoices {
                            models,
                            thinking_choices,
                        })
                    }
                    crate::runtime::acp_model::AcpModelProbeObservation::NotAdvertised => {
                        // Harness omitted model advertisements on session/new;
                        // preserve any existing cached choices instead of
                        // treating omission as revocation.
                        let existing = model_cache.get(&probe_key).unwrap_or_default();
                        Ok(crate::runtime::acp_model::RefreshFlightChoices {
                            models: existing.models,
                            thinking_choices: existing.thinking.default_choices,
                        })
                    }
                }
            })
            .await
            .map_err(|message| AcpModelRefreshError::ProbeFailed { message })?;
        // Resolve the refreshed thinking choices for this specific agent's
        // target model so the refresh response matches what the agent will see.
        let request = self
            .runtime_db()
            .acp_model_request(&identity.agent_id, identity.incarnation)
            .await
            .unwrap_or_default();
        let profile_model = self
            .config()
            .stored_config
            .runtime
            .acp
            .profile(&profile_name)
            .and_then(|profile| profile.model.clone());
        let target_model = request.resolve_model(profile_model).model.or_else(|| {
            state
                .acp_session_state
                .as_ref()
                .and_then(|session| session.current_model.clone())
        });
        let agent_thinking_choices = match (
            target_model.as_deref(),
            self.acp_model_cache().get(&cache_key),
        ) {
            (Some(model_id), Some(cached)) => cached
                .thinking
                .entry_for_model(model_id)
                .map(|entry| entry.choices.clone())
                .unwrap_or_default(),
            _ => refreshed.thinking_choices,
        };
        Ok(AcpModelRefreshOutcome {
            agent_id: identity.agent_id,
            profile: profile_name,
            choices: refreshed.models,
            thinking_choices: agent_thinking_choices,
        })
    }

    pub fn public_agent_detail(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentDetail, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        if !self
            .is_persistent_independent_agent(&identity)
            .map_err(PublicAgentError::Runtime)?
        {
            return Err(PublicAgentError::Private {
                agent_id: agent_id.to_string(),
            });
        }
        self.agent_detail_from_identity(identity)
            .map_err(PublicAgentError::Runtime)
    }

    pub fn operator_agent_detail(
        &self,
        agent_id: &str,
    ) -> std::result::Result<AgentDetail, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let identity = self
            .agent_identity_record(agent_id)
            .map_err(PublicAgentError::Runtime)?
            .ok_or_else(|| PublicAgentError::NotFound {
                agent_id: agent_id.to_string(),
            })?;
        self.agent_detail_from_identity(identity)
            .map_err(PublicAgentError::Runtime)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn set_detail_native_model_summary_fault(&self, message: Option<String>) {
        *self.inner.detail_native_model_summary_fault.lock().unwrap() = message;
    }

    fn build_detail_native_model_summary(
        &self,
        state: &AgentState,
    ) -> Result<crate::types::AgentListModelSummary> {
        #[cfg(any(test, feature = "http-test-support"))]
        if let Some(message) = self
            .inner
            .detail_native_model_summary_fault
            .lock()
            .unwrap()
            .clone()
        {
            return Err(anyhow!("{message}"));
        }
        crate::runtime::try_agent_model_list_summary_for_catalog(
            self.inner.registry.model_catalog().as_ref(),
            state,
        )
    }

    pub(super) fn agent_detail_from_identity(
        &self,
        identity: AgentIdentityRecord,
    ) -> Result<AgentDetail> {
        let mut deletion = self
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&identity.agent_id)?;
        if let Some(job) = deletion.as_mut() {
            crate::runtime_db::agent_deletion_cleanup::conflict_resolution::enrich_unversioned_workspace_diagnostic(
                self.runtime_db(),
                job,
            );
        }
        let bootstrap = self
            .runtime_db()
            .agent_bootstraps()
            .latest(&identity.agent_id)?
            .map(AgentBootstrapRecord::into_summary);
        let runtime_present = match self.inner.runtimes.try_read() {
            Ok(registry) => registry.agents.contains_key(&identity.agent_id),
            Err(_) => true,
        };
        let history_limbo = self
            .runtime_db()
            .agent_deletions()
            .history_limbo_diagnostic(&identity.agent_id, runtime_present)?;
        let canonical_relations = if history_limbo.is_some() {
            let (identity_lifecycle, lifecycle_fence) = match identity.status {
                AgentRegistryStatus::Active => (
                    crate::types::AgentIdentityLifecycle::Active,
                    crate::types::AgentLifecycleFenceState::Open,
                ),
                AgentRegistryStatus::Deleting => (
                    crate::types::AgentIdentityLifecycle::Deleting,
                    crate::types::AgentLifecycleFenceState::DeletionFenced,
                ),
                AgentRegistryStatus::Deleted => (
                    crate::types::AgentIdentityLifecycle::Deleted,
                    crate::types::AgentLifecycleFenceState::Tombstoned,
                ),
            };
            crate::types::AgentCanonicalRelationsProjection {
                agent_id: identity.agent_id.clone(),
                identity_lifecycle,
                lifecycle_fence,
                lineage: None,
                supervision: None,
                durability: None,
                lifecycle_attachment: None,
                capability_policy: None,
                message_policy: None,
                sources: Default::default(),
                resolution: crate::types::AgentCanonicalResolution::MissingEvidence,
                issues: vec![crate::types::AgentCanonicalProjectionIssue {
                    axis: crate::types::AgentCanonicalRelationAxis::Lineage,
                    resolution: crate::types::AgentCanonicalResolution::MissingEvidence,
                    detail:
                        "historical deletion limbo: canonical relations projection is missing; inspect deletion repair"
                            .into(),
                }],
            }
        } else {
            self.runtime_db()
                .agent_canonical_relations()
                .latest(&identity.agent_id)?
                .ok_or_else(|| anyhow!("missing canonical relations for {}", identity.agent_id))?
        };
        let lineage_children = self
            .runtime_db()
            .agent_canonical_relations()
            .lineage_children(&identity.agent_id)?;
        let agent_state = self
            .runtime_db()
            .agent_states()
            .latest(&identity.agent_id)?;
        let execution_driver = agent_state
            .as_ref()
            .map(|state| state.execution_driver.clone());
        let runtime_model = match agent_state.as_ref() {
            Some(state) if !state.execution_driver.is_native() => {
                let cache_key = self.acp_model_cache_key_for_state(&identity.agent_id, state);
                let request = self
                    .runtime_db()
                    .acp_model_request_scoped(&identity.agent_id, identity.incarnation)?;
                let cached_choices = cache_key
                    .as_ref()
                    .and_then(|key| self.acp_model_cache().get(key));
                let last_confirmed = crate::runtime::acp_model::LastConfirmedAcpState::from_session(
                    state.acp_session_state.as_deref(),
                );
                let loaded_runtime = self.inner.runtimes.try_read().ok().and_then(|registry| {
                    registry
                        .agents
                        .get(&identity.agent_id)
                        .filter(|entry| entry.accepts_host_access())
                        .map(|entry| entry.runtime.clone())
                });
                let acp_model = if let Some(runtime) = loaded_runtime {
                    runtime.live_acp_model_view(
                        &state.execution_driver,
                        last_confirmed,
                        request,
                        cached_choices,
                    )
                } else {
                    crate::runtime::acp_model::build_model_view(
                        &state.execution_driver,
                        last_confirmed,
                        &self.config().stored_config.runtime.acp,
                        request,
                        None,
                        cached_choices,
                    )
                };
                Some(holon_domain::RuntimeModelView::acp(acp_model))
            }
            Some(state) => match self.build_detail_native_model_summary(state) {
                Ok(model) => Some(holon_domain::RuntimeModelView::native((&model).into())),
                Err(error) => {
                    tracing::warn!(
                        agent_id = %identity.agent_id,
                        error = %error,
                        "omitting runtime_model from agent detail after native model summary failure"
                    );
                    None
                }
            },
            None => None,
        };
        Ok(AgentDetail {
            display_name: identity.display_name(),
            name: identity.name.clone(),
            created_at: identity.created_at,
            updated_at: identity.updated_at,
            identity: AgentIdentityView::from_owned_record(
                identity,
                &self.config().default_agent_id,
            ),
            canonical_relations,
            history_limbo,
            lineage_children,
            bootstrap,
            deletion,
            execution_driver,
            runtime_model,
        })
    }

    // Unscoped reference path retained for scoped projection equivalence tests.
    #[cfg(any(test, feature = "http-test-support"))]
    pub async fn operator_agent_state_projection(
        &self,
        agent_id: &str,
        task_limit: usize,
        timer_limit: usize,
    ) -> std::result::Result<AgentStateReadProjection, PublicAgentError> {
        let runtime = {
            let registry = self.inner.runtimes.read().await;
            registry
                .agents
                .get(agent_id)
                .filter(|entry| entry.accepts_host_access())
                .map(|entry| entry.runtime.clone())
        };

        if let Some(runtime) = runtime {
            crate::diagnostics::record_projection_state_source_loaded();
            return runtime
                .operator_state_read_projection(task_limit, timer_limit)
                .await
                .map_err(PublicAgentError::Runtime);
        }

        let identity = self.active_agent_identity(agent_id)?;
        crate::diagnostics::record_projection_state_source_storage();
        crate::diagnostics::record_projection_state_runtime_spawn_avoided();
        tracing::debug!(
            agent_id,
            state_projection_source = AgentStateProjectionSource::Storage.as_str(),
            "building public agent state projection"
        );
        let storage = self
            .agent_storage_read_only(agent_id)
            .map_err(PublicAgentError::Runtime)?;

        let cold_scheduling::HeldColdSchedulingRead {
            identity,
            state,
            timers,
            triggers: external_triggers,
            material: scheduling_material,
            reservations,
            observation,
        } = self
            .acquire_cold_scheduling_query_in(&identity, timer_limit, self.runtime_db(), true)
            .await
            .map_err(PublicAgentError::Runtime)?;
        let agent_started = std::time::Instant::now();
        let agent_state = state.unwrap_or_else(|| stopped_unloaded_agent(agent_id));
        let work_queue = self
            .cold_state_work_queue_with_observed_scheduling(
                &storage,
                &agent_state,
                &external_triggers,
            )
            .map_err(PublicAgentError::Runtime)?;
        let scheduling_posture = storage
            .agent_posture_projection_with_work_queue(&agent_state, &work_queue)
            .map_err(PublicAgentError::Runtime)?;
        let closure_projection = self
            .cold_scheduler_with_shared_scheduling(
                &storage,
                &agent_state,
                &work_queue,
                &scheduling_material,
            )
            .map_err(PublicAgentError::Runtime)?;
        let closure = RuntimeHandle::closure_decision_from_projection(
            &agent_state,
            &closure_projection,
            None,
        )
        .map_err(PublicAgentError::Runtime)?;
        let tasks_started = std::time::Instant::now();
        let (waits, active_task_count, tasks) = (|| -> Result<_> {
            let waits = storage
                .raw_unresolved_wait_conditions_for_agent(agent_id)?
                .into_iter()
                .take(50)
                .collect();
            let mut tasks = storage.latest_active_task_records(usize::MAX)?;
            let active_task_count = tasks.len();
            tasks.truncate(task_limit);
            Ok((waits, active_task_count, tasks))
        })()
        .map_err(PublicAgentError::Runtime)?;
        crate::diagnostics::record_projection_state_tasks(tasks_started.elapsed());
        if let Some(observation) = observation {
            observation.check().map_err(PublicAgentError::Runtime)?;
        }
        drop(reservations);
        let identity_status = identity.status;
        let agent = LightweightAgentStateProjection {
            identity: AgentIdentityView::from_owned_record(
                identity,
                &self.config().default_agent_id,
            ),
            active_task_count,
            lifecycle: AgentLifecycleHint::from_identity_and_status(
                agent_id,
                identity_status,
                agent_state.status.clone(),
            ),
            model: crate::runtime::agent_model_state_for_catalog(
                &RuntimeModelCatalog::from_config(&self.config()),
                &self.runtime_context_config(),
                &agent_state,
            ),
            agent: agent_state,
            scheduling_posture,
            closure,
            work_queue,
        };
        let active_work_item_count = agent.work_queue.items.len();
        let active_timer_count = scheduling_material
            .active_timer_count()
            .map_err(PublicAgentError::Runtime)?;
        crate::diagnostics::record_projection_state_agent(agent_started.elapsed());
        let material = crate::runtime::StateProjectionMaterial::default();
        Ok(AgentStateReadProjection {
            observation: None,
            waits,
            source: AgentStateProjectionSource::Storage,
            agent,
            tasks,
            timers,
            active_work_item_count,
            active_timer_count,
            external_triggers,
            material,
        })
    }

    /// Get an agent for the local control/status API, allowing private child
    /// agents in addition to public ones. This relies on the current local
    /// trusted control API boundary rather than hiding `agent_id`.
    pub async fn get_agent_for_local_status(
        &self,
        agent_id: &str,
    ) -> std::result::Result<RuntimeHandle, PublicAgentError> {
        self.active_agent_identity(agent_id)?;
        // Allow both Public and Private agents through the local status API.
        self.get_or_create_agent(agent_id)
            .await
            .map_err(PublicAgentError::Runtime)
    }

    pub async fn child_agent_summaries(
        &self,
        parent_agent_id: &str,
    ) -> Result<Vec<ChildAgentSummary>> {
        let mut children = Vec::new();
        for identity in self.inner.registry.child_identity_reads(parent_agent_id)? {
            if let Some(runtime) = self.try_get_loaded_runtime(&identity.agent_id).await {
                let read = runtime.child_agent_summary_observation().await?;
                children.push(ChildAgentSummary {
                    identity: AgentIdentityView::from_owned_record(
                        identity,
                        &self.config().default_agent_id,
                    ),
                    status: read.state.status.clone(),
                    current_run_id: read.state.current_run_id.clone(),
                    pending: read.state.pending,
                    active_task_count: read.active_task_count,
                    observability: read.observability,
                });
                continue;
            }
            let cold = self.acquire_cold_summary(&identity).await?;
            let active_task_count = cold.projection().active_tasks.len();
            let observability = cold.observability()?;
            children.push(ChildAgentSummary {
                identity: AgentIdentityView::from_owned_record(
                    cold.identity,
                    &self.config().default_agent_id,
                ),
                status: cold.state.status,
                current_run_id: cold.state.current_run_id,
                pending: cold.state.pending,
                active_task_count,
                observability,
            });
        }
        children.sort_by(|left, right| left.identity.agent_id.cmp(&right.identity.agent_id));
        Ok(children)
    }
}
