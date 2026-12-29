use super::super::{
    mutation_owner::MutationOwnerError,
    resident_input_evidence::InputEvidenceReadError,
    resident_scheduling::SchedulingReadError,
    resident_task::TaskReadError,
    resident_work::{WorkCompletionDeliveries, WorkReadError},
    resource_observation::ResourceFreshness,
};
use super::*;
use crate::diagnostics::io_probe::ReadyContextOutcome;
use crate::types::{
    AgentCapabilityFamily, AgentCapabilityPolicyRecord, AgentIdentityRecord, AgentPolicyEffect,
};

pub(in crate::runtime) struct ContextToolPolicy {
    identity_revision: u64,
    generation: u64,
    tools: ContextToolFamilies,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) struct ContextToolFamilies(u8);

impl ContextToolFamilies {
    fn bit(family: AgentCapabilityFamily) -> u8 {
        1 << match family {
            AgentCapabilityFamily::CoreAgent => 0,
            AgentCapabilityFamily::LocalEnvironment => 1,
            AgentCapabilityFamily::Web => 2,
            AgentCapabilityFamily::AgentCreation => 3,
            AgentCapabilityFamily::AuthorityExpanding => 4,
            AgentCapabilityFamily::ExternalTrigger => 5,
        }
    }

    pub(in crate::runtime) fn allows(self, family: AgentCapabilityFamily) -> bool {
        self.0 & Self::bit(family) != 0
    }

    fn from_policy(policy: Option<AgentCapabilityPolicyRecord>) -> Self {
        let Some(policy) = policy else {
            return Self(u8::MAX);
        };
        let mut allowed = 0;
        for rule in policy.rules {
            let bit = Self::bit(rule.family);
            match rule.effect {
                AgentPolicyEffect::Allow => allowed |= bit,
                AgentPolicyEffect::Deny => allowed &= !bit,
            }
        }
        Self(allowed)
    }
}

impl RuntimeHandle {
    pub(in crate::runtime) async fn prepare_prompt_preview(
        &self,
        message: &MessageEnvelope,
    ) -> Result<EffectivePrompt> {
        let retries = match ContextCaptureMode::Preview
            .measure_ready(
                Stage::PreviewReadyCapture,
                Box::pin(self.capture_ready_prompt_preview_once(message)),
                ready_capture_outcome,
            )
            .await
        {
            Ok((prepared, deletion_fence)) => {
                let prompt = self.project_loaded_context_prompt(prepared)?;
                #[cfg(test)]
                self.inner
                    .runtime_db
                    .await_preview_before_return_checkpoint_for_tests()
                    .await;
                match deletion_fence.verify_before_return(&self.inner.runtime_db, true)? {
                    crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionVerdict::Valid => {
                        return Ok(prompt);
                    }
                    crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionVerdict::AgentDeletingOrRetired {
                        status,
                        deleting_in_progress,
                    } => {
                        return Err(
                            crate::runtime_db::cached_scoped_evidence_reader::PreviewAgentDeletingOrRetiredError {
                                scope: self.inner.resources.scope.clone(),
                                status,
                                deleting_in_progress,
                            }
                            .into(),
                        );
                    }
                    crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => {
                        ContextPreparationRetries {
                            unstable_acquisitions: 1,
                            ..Default::default()
                        }
                    }
                }
            }
            Err(error) if ready_context_requires_preparation(&error) => {
                ContextPreparationRetries::after(&error)
            }
            Err(error) => return Err(error),
        };
        self.prepare_loaded_preview_prompt(message, retries).await
    }

    pub(super) async fn capture_ready_turn_context(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        admission: Option<ContextAdmissionPlan<'_>>,
        expected: Option<&Arc<resident_state::AgentSnapshot>>,
    ) -> Result<PreparedLoadedContext> {
        let db = &self.inner.runtime_db;
        db.check_read_scope()?;
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .ok_or(ContextNeedsPreparation::Publication)?;
        if expected.is_some_and(|planned| !Arc::ptr_eq(planned, &root)) {
            return Err(AdmissionContextChanged.into());
        }
        let identity = root
            .identity
            .as_deref()
            .ok_or(ContextNeedsPreparation::Identity)?;
        anyhow::ensure!(
            identity.agent_id == message.agent_id
                && identity.agent_id == root.state.id
                && identity.incarnation == self.inner.identity_incarnation
                && identity.incarnation == root.token.identity_incarnation
                && identity.status == crate::types::AgentRegistryStatus::Active,
            "Context identity is outside the active publication scope"
        );
        if self.inner.resources.registry.freshness()? != ResourceFreshness::Ready {
            return Err(ContextNeedsPreparation::Resources.into());
        }
        let (mode, tools) = if admission.is_some() {
            (ContextCaptureMode::Admission, None)
        } else {
            (
                ContextCaptureMode::Execution,
                Some(
                    self.ready_context_tool_policy(identity)
                        .ok_or(ContextNeedsPreparation::ToolPolicy)?,
                ),
            )
        };
        let prepared = self
            .capture_loaded_context(
                ContextPublication::Ready(&root),
                mode,
                message,
                continuation,
                fallback_model,
                admission.is_none(),
                admission,
            )
            .await?;
        let current = self
            .inner
            .mutation_owner
            .capture()?
            .ok_or(ContextNeedsPreparation::Publication)?;
        if !Arc::ptr_eq(&current, &root) {
            return if expected.is_some() {
                Err(AdmissionContextChanged.into())
            } else {
                Err(ContextDependencyChanged.into())
            };
        }
        if tools.is_some_and(|tools| self.ready_context_tool_policy(identity) != Some(tools)) {
            return Err(ContextNeedsPreparation::ToolPolicy.into());
        }
        db.check_read_scope()?;
        Ok(prepared)
    }

    async fn capture_ready_prompt_preview_once(
        &self,
        message: &MessageEnvelope,
    ) -> Result<(
        PreparedLoadedContext,
        crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
    )> {
        self.inner.runtime_db.check_read_scope()?;
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .ok_or(ContextNeedsPreparation::Publication)?;
        if !self.preview_scheduler_has_facts(&root)? {
            return Err(ContextNeedsPreparation::SchedulerCoverage.into());
        }
        let identity = root
            .identity
            .as_deref()
            .ok_or(ContextNeedsPreparation::Identity)?;
        let tool_policy = self
            .ready_context_tool_policy(identity)
            .ok_or(ContextNeedsPreparation::ToolPolicy)?;
        if self.inner.resources.registry.freshness()? != ResourceFreshness::Ready {
            return Err(ContextNeedsPreparation::Resources.into());
        }
        let _admission = if root.state.status != AgentStatus::Stopped {
            Some(self.resident_snapshot_lease()?)
        } else {
            None
        };
        let (prepared, deletion_fence) = self
            .capture_loaded_preview_context(ContextPublication::Ready(&root), message)
            .await?;
        let current = self
            .inner
            .mutation_owner
            .capture()?
            .ok_or(ContextNeedsPreparation::Publication)?;
        if !Arc::ptr_eq(&current, &root) {
            return Err(ContextNeedsPreparation::Publication.into());
        }
        if !self.preview_scheduler_has_facts(&root)? {
            return Err(ContextNeedsPreparation::SchedulerCoverage.into());
        }
        if self.ready_context_tool_policy(identity) != Some(tool_policy) {
            return Err(ContextNeedsPreparation::ToolPolicy.into());
        }
        self.inner.runtime_db.check_read_scope()?;
        Ok((prepared, deletion_fence))
    }

    async fn prepare_loaded_preview_prompt(
        &self,
        message: &MessageEnvelope,
        mut retries: ContextPreparationRetries,
    ) -> Result<EffectivePrompt> {
        loop {
            if matches!(
                self.inner.mutation_owner.capture(),
                Err(MutationOwnerError::NeedsReconcile(_))
            ) {
                drop(
                    ContextCaptureMode::Preview
                        .measure(Stage::OwnerAcquisition, self.begin_context_capture())
                        .await?,
                );
            }
            self.ensure_context_resources().await?;
            match self
                .build_loaded_preview_prompt(message, retries.unstable_acquisitions)
                .await
            {
                Err(error)
                    if retries.writers < 2
                        && error
                            .downcast_ref::<crate::host::context_resources::ContextResourceWritersActive>()
                            .is_some() =>
                {
                    retries.writers += 1;
                    tracing::debug!(
                        agent_id = %message.agent_id,
                        writer_retries = retries.writers,
                        "re-entering Preview context preparation after a resource writer raced capture"
                    );
                }
                Err(error)
                    if retries.sources
                        < super::super::resource_refresh::RESOURCE_SOURCE_CHANGE_REPREPARES
                        && super::super::resource_refresh::is_resource_preparation_conflict(&error) =>
                {
                    retries.sources += 1;
                    tracing::debug!(
                        agent_id = %message.agent_id,
                        source_changes = retries.sources,
                        "re-preparing Preview context after the resource source changed"
                    );
                }
                result => return result,
            }
        }
    }

    #[inline(never)]
    fn build_loaded_preview_prompt<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        prior_attempts: usize,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<EffectivePrompt>> + Send + 'a>>
    {
        Box::pin(async move {
            use crate::runtime_db::cached_scoped_evidence_reader::{
                PreviewAgentDeletingOrRetiredError, PreviewDeletionVerdict,
            };

            self.await_initial_resources().await;
            for attempt in prior_attempts..3 {
                let outcome = async {
                    let mut mutation = ContextCaptureMode::Preview
                        .measure(Stage::OwnerAcquisition, self.begin_context_capture())
                        .await?;
                    let root = mutation.capture_published_root()?;
                    if !self.preview_scheduler_has_facts(&root)? {
                        mutation.prepare_preview_scheduler_facts(&root).await?;
                    }
                    drop(root);
                    let (prepared, deletion_fence) = self
                        .capture_loaded_preview_context(
                            ContextPublication::Reserved(&mut mutation),
                            message,
                        )
                        .await?;
                    drop(mutation);
                    let prompt = self.project_loaded_context_prompt(prepared)?;
                    #[cfg(test)]
                    self.inner
                        .runtime_db
                        .await_preview_before_return_checkpoint_for_tests()
                        .await;
                    match deletion_fence.verify_before_return(&self.inner.runtime_db, true)? {
                        PreviewDeletionVerdict::Valid => Ok(prompt),
                        PreviewDeletionVerdict::AgentDeletingOrRetired {
                            status,
                            deleting_in_progress,
                        } => Err(PreviewAgentDeletingOrRetiredError {
                            scope: self.inner.resources.scope.clone(),
                            status,
                            deleting_in_progress,
                        }
                        .into()),
                        PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => {
                            Err(ContextDependencyChanged.into())
                        }
                    }
                }
                .await;
                match outcome {
                    Ok(prompt) => return Ok(prompt),
                    Err(error) if context_dependencies_changed(&error) => {
                        tracing::debug!(
                            agent_id = %message.agent_id,
                            attempt = attempt + 1,
                            "retrying Preview context acquisition after dependency or turn deletion change"
                        );
                        tokio::task::yield_now().await;
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(
                anyhow::Error::new(ContextPreparationRetryExhausted).context(
                    crate::runtime_error::RuntimeError::new(
                        crate::runtime_error::RuntimeErrorDomain::Conflict,
                        "context_preparation_retry_exhausted",
                        "Context preparation is waiting for stable configuration and dependencies",
                    )
                    .with_retryable(true),
                ),
            )
        })
    }

    async fn capture_loaded_preview_context(
        &self,
        mut publication: ContextPublication<'_>,
        message: &MessageEnvelope,
    ) -> Result<(
        PreparedLoadedContext,
        crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
    )> {
        use crate::runtime_db::{
            cached_scoped_evidence_reader::{
                CachedScopedEvidenceReader, PreviewDeletionFence, ScopedEvidenceReadError,
            },
            context_inputs::ContextDurableRead,
            episode_snapshot::{
                load_episode_memory_snapshot_in, verify_resident_episodes_current_in,
                EpisodeMemoryLoadScope,
            },
        };

        let capture_mode = ContextCaptureMode::Preview;
        let config_version = self.inner.config_snapshot.load_full();
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let scope = &self.inner.resources.scope;
        let metadata_request = active_task_request();
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::TaskPreparation,
                    owner.prepare_context_tasks(&metadata_request),
                )
                .await?;
        }
        let root = publication.root()?;
        let metadata = capture_context_tasks(&root, &metadata_request, scope)?;
        let state = metadata.state.clone();
        anyhow::ensure!(
            metadata.token.identity_incarnation == scope.identity_incarnation
                && state.id == scope.agent_id,
            "context Task publication differs"
        );

        #[cfg(test)]
        if self
            .inner
            .context_capture_checkpoint
            .before_resources
            .swap(false, Ordering::SeqCst)
        {
            self.inner.context_capture_checkpoint.reached.notify_one();
            self.inner
                .context_capture_checkpoint
                .release
                .notified()
                .await;
        }
        let resource_token = root.token;
        let observation =
            self.capture_context_resources_from_root(&state, &root, &config_version)?;
        drop(root);

        #[cfg(test)]
        if self
            .inner
            .context_capture_checkpoint
            .after_resources
            .swap(false, Ordering::SeqCst)
        {
            self.inner.context_capture_checkpoint.reached.notify_one();
            self.inner
                .context_capture_checkpoint
                .release
                .notified()
                .await;
        }
        let model = super::super::prepare_agent_model_state_for_turn(
            &config_version.model_catalog,
            &config_version.base_context_config,
            &state,
            None,
            scope,
        )?;
        let mut config = config_version.base_context_config.clone();
        if config_version.provider_reconfig.is_some() {
            let policy = &model.model.resolved_policy;
            config.prompt_budget_estimated_tokens = policy.prompt_budget_estimated_tokens;
            config.compaction_trigger_estimated_tokens = policy.compaction_trigger_estimated_tokens;
            config.compaction_keep_recent_estimated_tokens =
                policy.compaction_keep_recent_estimated_tokens;
        }
        config.prompt_budget_estimated_tokens = config
            .prompt_budget_estimated_tokens
            .checked_sub(crate::prompt::time::RUNTIME_TIME_RESERVED_TOKENS)
            .ok_or_else(|| anyhow!("context budget cannot reserve runtime time"))?;

        let task_request = context_task_request(&metadata.tasks, &state, record_limit, byte_limit)?;
        drop(metadata);
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::TaskPreparation,
                    owner.prepare_context_tasks(&task_request),
                )
                .await?;
        }
        let planned_tasks =
            capture_context_tasks(publication.root()?.as_ref(), &task_request, scope)?.tasks;
        let work_request = context_work_capture_request(&state);
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::WorkPreparation,
                    owner.prepare_owner_work_request(&work_request),
                )
                .await?;
        }
        anyhow::ensure!(state.id == message.agent_id, "context input agent mismatch");
        let workspace = self.workspace_view_from_state(&state)?;
        let history_policy =
            turn::context_history_preparation(&state.id, &model.model.effective_model);
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::SchedulingPreparation,
                    owner.prepare_owner_scheduling_only_request(
                        &super::super::resident_scheduling::SchedulingCaptureRequest::current(),
                    ),
                )
                .await?;
        }
        let root = publication.root()?;
        if root.token != resource_token {
            let source =
                self.context_resource_source_with_root(&root.state, &config_version, &root)?;
            if &source != observation.source() {
                return Err(ContextDependencyChanged.into());
            }
        }
        let planned_scheduling = match &publication {
            ContextPublication::Ready(_) => root.capture_context_scheduling_plan(scope)?,
            ContextPublication::Reserved(owner) => owner.capture_context_scheduling_plan()?,
        };
        let planned_work = root
            .work
            .as_ref()
            .ok_or(WorkReadError::IncompleteLive)?
            .capture(&work_request)?;
        validate_work_selection(&planned_work, &planned_work)?;
        let latest_tasks = capture_context_tasks(root.as_ref(), &task_request, scope)?.tasks;
        validate_task_selection(&planned_tasks, &latest_tasks)?;
        anyhow::ensure!(planned_work.scope == *scope, "context Work scope mismatch");
        anyhow::ensure!(
            planned_scheduling.read.state.as_ref() == root.state.as_ref()
                && planned_scheduling.read.scheduling.scope == planned_work.scope,
            "context Scheduling publication differs"
        );
        let planned_scheduling_revision = planned_scheduling.read.scheduling.revision;
        let active_timers = planned_scheduling.read.scheduling.active_timer_count()?;
        let owned_triggers = planned_scheduling.read.scheduling.clone_trigger_records()?;
        let triggers = &owned_triggers.records;
        let projection = planned_work.context_work_queue(&root.state, triggers)?;
        let bound_work = root
            .state
            .current_execution_binding
            .as_ref()
            .and_then(|binding| binding.work_item_id.as_deref())
            .map(|id| captured_work_item(&planned_work, id))
            .transpose()?
            .flatten();
        let completion_work_ids = completion_work_item_ids(bound_work.as_ref(), &projection)?;

        let completion_deliveries = if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::CompletionDeliveryPreparation,
                    Box::pin(
                        owner.prepare_owner_completion_deliveries(
                            &planned_work,
                            &completion_work_ids,
                        ),
                    ),
                )
                .await?
        } else {
            self.ready_completion_deliveries(root.as_ref(), &planned_work, &completion_work_ids)?
        };
        drop(root);

        let root = publication.root()?;
        if root.token != resource_token {
            let source =
                self.context_resource_source_with_root(&root.state, &config_version, &root)?;
            if &source != observation.source() {
                return Err(ContextDependencyChanged.into());
            }
        }
        let current_work = root
            .work
            .as_ref()
            .ok_or(WorkReadError::IncompleteLive)?
            .capture(&work_request)?;
        validate_work_selection(&planned_work, &current_work)?;
        let current_tasks = capture_context_tasks(root.as_ref(), &task_request, scope)?.tasks;
        validate_task_selection(&planned_tasks, &current_tasks)?;
        let current_scheduling = root
            .scheduling
            .as_ref()
            .ok_or(SchedulingReadError::IncompleteLive)?;
        if current_scheduling.scope() != &planned_work.scope
            || current_scheduling.coverage().revision != planned_scheduling_revision
        {
            return Err(ContextDependencyChanged.into());
        }
        let identity_record = root
            .identity
            .as_deref()
            .context("context identity is not published")?
            .clone();
        anyhow::ensure!(
            identity_record.agent_id == root.state.id
                && identity_record.incarnation == root.token.identity_incarnation
                && identity_record.status == crate::types::AgentRegistryStatus::Active,
            "context identity is outside the active publication scope"
        );
        let queue_posture = root
            .queue_posture
            .context("preview Queue facts are unpublished")?;
        let scheduler_events = root
            .scheduler_events
            .context("preview Event facts are unpublished")?;
        let published_state = root.state.clone();
        let resident_episodes = root.episodes.clone();
        let captured_token = root.token;
        drop(root);

        let policy = match &publication {
            ContextPublication::Ready(_) => self
                .ready_context_tool_policy(&identity_record)
                .ok_or(ContextNeedsPreparation::ToolPolicy)?,
            ContextPublication::Reserved(_) => capture_mode
                .measure_sync(Stage::ContextToolPolicyPreparation, || {
                    self.prepare_context_tool_policy(&identity_record)
                })?,
        };
        let tools = Some(
            self.captured_context_tools(&published_state, None, policy)
                .await?,
        );
        let execution = capture_mode.measure_sync(Stage::WorkspacePublication, || {
            self.inner.runtime_db.with_workspace_context(|context| {
                workspace::execution_snapshot_from_workspace_context(
                    &published_state.execution_profile,
                    &workspace,
                    &published_state.attached_workspaces,
                    context,
                )
            })
        })?;

        let now = self.now();
        let acquisition_timer = crate::diagnostics::attribution::CONTEXT_ACQUIRE.start();
        let (records, deletion_fence) =
            capture_mode.measure_sync(Stage::ResidentCapture, || {
                self.inner
                    .runtime_db
                    .read_for_preparation_labelled("context.preview", |tx| {
                        let deletion_fence = PreviewDeletionFence::observe_tx(tx, scope)?;
                        let scope_read =
                            ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                        if scope_read.facts().identity.as_ref() != Some(&identity_record) {
                            return Err(ContextDependencyChanged.into());
                        }
                        let actual_control_revision = scope_read
                            .facts()
                            .control_revision
                            .ok_or(ContextDependencyChanged)?;
                        let persisted_state = scope_read
                            .facts()
                            .state
                            .as_ref()
                            .ok_or(ContextDependencyChanged)?;
                        let effective_state =
                            resolve_preview_effective_state(persisted_state, &published_state)?;

                        let reader = CachedScopedEvidenceReader::new(
                            tx,
                            scope.clone(),
                            &scope_read,
                            super::super::versioned_domain::ScopeLiveness::ActiveOnly,
                            Some(actual_control_revision),
                        )
                        .and_then(|reader| {
                            reader.with_captured_work(
                                &current_work,
                                &effective_state,
                                triggers,
                                completion_deliveries.as_deref(),
                            )
                        })
                        .and_then(|reader| reader.with_captured_tasks(&current_tasks))
                        .and_then(|reader| {
                            reader.with_scheduling_revision(scope, planned_scheduling_revision)
                        })
                        .map_err(map_scoped_preview_read_error)?
                        .with_reference_warning_deduper(
                            &self.inner.recent_turn_reference_warning_deduper,
                        );

                        let continuation = ContextCaptureMode::Preview.measure_sync(
                            Stage::PreviewSchedulerPreflight,
                            || {
                                compute_preview_continuation_from_reader(
                                    &reader,
                                    &effective_state,
                                    &current_work,
                                    &current_tasks,
                                    triggers,
                                    active_timers,
                                    queue_posture,
                                    scheduler_events,
                                    now,
                                    message,
                                )
                            },
                        )?;

                        let episode_scope = EpisodeMemoryLoadScope {
                            agent_id: scope.agent_id.clone(),
                            identity_incarnation: scope.identity_incarnation,
                        };
                        let verified_episodes = resident_episodes
                            .as_deref()
                            .map(|episodes| {
                                verify_resident_episodes_current_in(
                                    tx,
                                    &episode_scope,
                                    &effective_state,
                                    episodes,
                                    config.recent_episode_candidates,
                                )
                            })
                            .transpose()?
                            .flatten();
                        let episodes = match verified_episodes {
                            Some(episodes) => {
                                episodes.selected(config.recent_episode_candidates)?
                            }
                            None => load_episode_memory_snapshot_in(
                                tx,
                                &episode_scope,
                                config.recent_episode_candidates,
                                None,
                            )?
                            .require_current()?
                            .episodes
                            .into_iter()
                            .map(Arc::new)
                            .collect(),
                        };

                        let records = crate::context::acquire_scoped_context_records(
                            &reader,
                            Arc::clone(&effective_state),
                            message,
                            continuation.as_ref(),
                            &config,
                            history_policy,
                            episodes,
                            crate::context::ContextAcquisitionReport::default(),
                            Some(projection),
                            None,
                        )?;
                        Ok((records, deletion_fence))
                    })
            })?;

        let acquired = records.into_durable_inputs(
            std::borrow::Cow::Owned(execution),
            crate::context::ContextSnapshotSkills::Observed(observation.clone()),
        );
        let snapshot = acquired.observe_loaded(observation.clone())?;
        drop(acquisition_timer);

        #[cfg(test)]
        if self
            .inner
            .context_capture_checkpoint
            .armed
            .swap(false, Ordering::SeqCst)
        {
            self.inner.context_capture_checkpoint.reached.notify_one();
            self.inner
                .context_capture_checkpoint
                .release
                .notified()
                .await;
        }
        if publication.root()?.token != captured_token {
            return Err(ContextDependencyChanged.into());
        }
        if !Arc::ptr_eq(&config_version, &self.inner.config_snapshot.load_full()) {
            return Err(ContextConfigurationChanged.into());
        }
        let identity =
            AgentIdentityView::from_record(&identity_record, &self.inner.default_agent_id);
        Ok((
            PreparedLoadedContext {
                snapshot,
                identity,
                material: crate::prompt::ResourcePromptMaterial {
                    observation,
                    model: Some(model),
                },
                tools,
                admission_source_matches: false,
                deletion_fence: Some(deletion_fence.clone()),
            },
            deletion_fence,
        ))
    }

    pub(super) fn ready_completion_deliveries(
        &self,
        root: &resident_state::AgentSnapshot,
        work: &CapturedWork,
        work_ids: &BTreeSet<String>,
    ) -> Result<Option<Arc<WorkCompletionDeliveries>>> {
        let mut needed = work_ids
            .iter()
            .filter(|id| matches!(work.latest_results.get(*id), Some(None)))
            .peekable();
        if needed.peek().is_none() {
            return Ok(None);
        }
        let generation = self
            .inner
            .runtime_db
            .evidence()
            .delivery_summary_generation();
        let covered = root
            .work
            .as_ref()
            .and_then(|work| work.completion_deliveries.as_ref())
            .filter(|view| {
                view.generation == generation && needed.all(|id| view.summaries.contains_key(id))
            })
            .ok_or(ContextNeedsPreparation::CompletionDelivery)?;
        Ok(Some(covered.clone()))
    }

    pub(super) fn ready_context_tool_policy(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Option<ContextToolFamilies> {
        if self.inner.host_bridge.is_none() {
            return Some(ContextToolFamilies(u8::MAX));
        }
        let published = self.inner.context_tool_policy.load();
        let policy = published.as_ref()?;
        (policy.identity_revision == identity.revision
            && Some(policy.generation) == self.inner.runtime_db.capability_policy_generation())
        .then_some(policy.tools)
    }

    pub(super) fn prepare_context_tool_policy(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Result<ContextToolFamilies> {
        if let Some(tools) = self.ready_context_tool_policy(identity) {
            return Ok(tools);
        }
        let db = &self.inner.runtime_db;
        let generation = db.capability_policy_generation();
        let policy = db
            .agent_canonical_relations()
            .prepare_capability_policy(identity)?;
        let tools = ContextToolFamilies::from_policy(policy);
        if let Some(generation) =
            generation.filter(|generation| Some(*generation) == db.capability_policy_generation())
        {
            self.inner
                .context_tool_policy
                .store(Some(Arc::new(ContextToolPolicy {
                    identity_revision: identity.revision,
                    generation,
                    tools,
                })));
        }
        Ok(tools)
    }
}

pub(super) fn ready_capture_outcome<T>(result: &Result<T>) -> ReadyContextOutcome {
    use super::super::resource_observation::ResourceObservationError;
    use ReadyContextOutcome as Outcome;

    let Err(error) = result else {
        return Outcome::Ready;
    };
    if let Some(need) = error.downcast_ref::<ContextNeedsPreparation>() {
        return match need {
            ContextNeedsPreparation::Publication => Outcome::Publication,
            ContextNeedsPreparation::Identity => Outcome::Identity,
            ContextNeedsPreparation::Resources => Outcome::ResourcesNotReady,
            ContextNeedsPreparation::ToolPolicy => Outcome::ToolPolicy,
            ContextNeedsPreparation::SchedulerCoverage => Outcome::SchedulerCoverage,
            ContextNeedsPreparation::Episodes => Outcome::Episodes,
            ContextNeedsPreparation::CompletionDelivery => Outcome::CompletionDelivery,
        };
    }
    if error.is::<AdmissionContextChanged>() {
        return Outcome::Publication;
    }
    if !ready_context_requires_preparation(error) {
        return Outcome::Failed;
    }
    if error.is::<MutationOwnerError>() {
        return Outcome::PendingRecovery;
    }
    if error.is::<crate::host::context_resources::ContextResourceWritersActive>() {
        return Outcome::ResourceWriter;
    }
    if let Some(resource) = error.downcast_ref::<ResourceObservationError>() {
        return match resource {
            ResourceObservationError::SourceChanged => Outcome::ResourceSourceChanged,
            ResourceObservationError::NotReady(_) => Outcome::ResourcesNotReady,
            _ => Outcome::DependenciesChanged,
        };
    }
    if error.is::<InputEvidenceReadError>() || error.is::<InputEvidenceSnapshotError>() {
        return Outcome::Input;
    }
    if error.is::<WorkReadError>() {
        return Outcome::Work;
    }
    if error.is::<TaskReadError>() {
        return Outcome::Task;
    }
    if error.is::<SchedulingReadError>() {
        return Outcome::Scheduling;
    }
    Outcome::DependenciesChanged
}

pub(super) fn ready_context_requires_preparation(error: &anyhow::Error) -> bool {
    error.is::<ContextNeedsPreparation>()
        || error.is::<ContextDependencyChanged>()
        || error.is::<ContextConfigurationChanged>()
        || error.is::<InputEvidenceReadError>()
        || super::super::resource_refresh::is_resource_preparation_conflict(error)
        || error.is::<crate::host::context_resources::ContextResourceWritersActive>()
        || matches!(
            error.downcast_ref::<MutationOwnerError>(),
            Some(MutationOwnerError::NeedsReconcile(_))
        )
        || matches!(
            error.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(
                InputEvidenceSnapshotError::NeedsPreparation { .. }
                    | InputEvidenceSnapshotError::NotPreparedYet { .. }
                    | InputEvidenceSnapshotError::PreparationFailed { .. }
                    | InputEvidenceSnapshotError::UnprovableAttemptTurn(_)
            )
        )
        || matches!(
            error.downcast_ref::<WorkReadError>(),
            Some(
                WorkReadError::IncompleteLive
                    | WorkReadError::WindowExpansion { .. }
                    | WorkReadError::NeedsPreparation(_)
                    | WorkReadError::TurnWaitsNotPrepared(_)
                    | WorkReadError::TaskWaitsNotPrepared(_)
                    | WorkReadError::TriggerWaitsNotPrepared(_)
            )
        )
        || matches!(
            error.downcast_ref::<TaskReadError>(),
            Some(
                TaskReadError::IncompleteActive
                    | TaskReadError::IncompleteResults
                    | TaskReadError::NeedsPreparation(_)
                    | TaskReadError::WindowExpansion
            )
        )
        || matches!(
            error.downcast_ref::<SchedulingReadError>(),
            Some(
                SchedulingReadError::IncompleteLive
                    | SchedulingReadError::NeedsHistory
                    | SchedulingReadError::NeedsPreparation(_)
            )
        )
}

pub(super) fn map_scoped_preview_read_error(error: anyhow::Error) -> anyhow::Error {
    use crate::runtime_db::cached_scoped_evidence_reader::ScopedEvidenceReadError;

    match error.downcast_ref::<ScopedEvidenceReadError>() {
        Some(
            ScopedEvidenceReadError::ControlRevisionMismatch { .. }
            | ScopedEvidenceReadError::WorkPublicationMismatch { .. }
            | ScopedEvidenceReadError::TaskPublicationMismatch { .. }
            | ScopedEvidenceReadError::SchedulingPublicationMismatch { .. },
        ) => ContextDependencyChanged.into(),
        _ => error,
    }
}

pub(in crate::runtime) fn resolve_preview_effective_state(
    persisted: &Arc<AgentState>,
    published: &Arc<AgentState>,
) -> Result<Arc<AgentState>> {
    let mut normalized_persisted = persisted.as_ref().clone();
    normalized_persisted.pending = published.pending;
    normalized_persisted.acp_model = published.acp_model.clone();
    normalized_persisted.provider_cooldown_wait = published.provider_cooldown_wait.clone();
    if &normalized_persisted == published.as_ref() {
        return Ok(Arc::clone(published));
    }

    // Out-of-band settled turn-content deletion (`delete_turn_content`) updates
    // `agent_states` directly while idle without advancing `MutationOwner`.
    // Accept only that exact monotonic scrub shape; any real control change
    // triggers `ContextDependencyChanged` so `Preview` retries on the new root.
    if published.current_run_id.is_none()
        && normalized_persisted.current_run_id.is_none()
        && normalized_persisted.working_memory.compression_epoch
            > published.working_memory.compression_epoch
    {
        let builder_only_cleared = normalized_persisted.working_memory.active_episode_builder
            == published.working_memory.active_episode_builder
            || normalized_persisted
                .working_memory
                .active_episode_builder
                .is_none();
        let episode_id_only_cleared = normalized_persisted.working_memory.active_episode_id
            == published.working_memory.active_episode_id
            || normalized_persisted
                .working_memory
                .active_episode_id
                .is_none();
        let turn_id_only_cleared = normalized_persisted.current_turn_id
            == published.current_turn_id
            || normalized_persisted.current_turn_id.is_none();
        let binding_only_cleared = normalized_persisted.current_execution_binding
            == published.current_execution_binding
            || normalized_persisted.current_execution_binding.is_none();
        if builder_only_cleared
            && episode_id_only_cleared
            && turn_id_only_cleared
            && binding_only_cleared
        {
            let mut probe = normalized_persisted.clone();
            probe.working_memory.compression_epoch = published.working_memory.compression_epoch;
            probe.working_memory.active_episode_builder =
                published.working_memory.active_episode_builder.clone();
            probe.working_memory.active_episode_id =
                published.working_memory.active_episode_id.clone();
            probe.current_turn_id = published.current_turn_id.clone();
            probe.current_execution_binding = published.current_execution_binding.clone();
            if &probe == published.as_ref() {
                return Ok(Arc::new(normalized_persisted));
            }
        }
    }

    Err(ContextDependencyChanged.into())
}

#[allow(clippy::too_many_arguments)]
fn compute_preview_continuation_from_reader(
    reader: &crate::runtime_db::cached_scoped_evidence_reader::CachedScopedEvidenceReader<'_>,
    state: &AgentState,
    work: &CapturedWork,
    tasks: &CapturedTasks,
    triggers: &[crate::types::ExternalTriggerRecord],
    active_timers: usize,
    queue_posture: crate::queue::QueuePostureFacts,
    scheduler_events: crate::runtime_db::current_query::SchedulerEventFacts,
    now: chrono::DateTime<chrono::Utc>,
    message: &MessageEnvelope,
) -> Result<Option<ContinuationResolution>> {
    use super::super::{
        scheduler::{
            SchedulerAgentSnapshot, SchedulerObservations, SchedulerProjection,
            SCHEDULER_BRIEF_LIMIT,
        },
        task_reads::active_task_records,
    };

    let Some(trigger) = ContinuationTrigger::from_message(message, None) else {
        return Ok(None);
    };
    let active_tasks = active_task_records(tasks)?
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let unresolved = work.unresolved_wait_conditions()?;
    let active_waits = work
        .context_active_wait_conditions()?
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let mut activation_waits = unresolved
        .into_iter()
        .map(|wait| wait.clone())
        .collect::<Vec<_>>();
    activation_waits.sort_by(|left, right| left.id.cmp(&right.id));

    let briefs = reader.briefs(SCHEDULER_BRIEF_LIMIT)?;
    let latest_success = briefs
        .iter()
        .filter(|brief| brief.kind.is_success())
        .map(|brief| brief.created_at)
        .max();
    let runtime_error = scheduler_events
        .latest_runtime_error
        .is_some_and(|at| latest_success.is_none_or(|success| at > success));
    let ranked_work = work.queue_work_ranks(state, triggers)?;
    let work_selection = work.scheduler_work_selection(state, &ranked_work)?;
    let execution_snapshot = reader.execution_protocol_state(&state.id)?;

    let projection = SchedulerProjection::from_selected_observations(
        SchedulerAgentSnapshot::from_state(state),
        state.pending,
        work_selection,
        SchedulerObservations {
            active_tasks,
            has_interrupted_replay: queue_posture.has_interrupted,
            active_wait_conditions: &active_waits,
            activation_waits,
            execution_snapshot,
            active_timers,
            runtime_error,
        },
        now,
    );
    let prior = RuntimeHandle::closure_decision_from_projection(state, &projection, None)?;
    Ok(Some(resolve_continuation(&prior, &trigger)))
}
