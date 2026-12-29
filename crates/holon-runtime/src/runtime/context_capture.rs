//! Owner-coherent acquisition for loaded runtimes; projection consumes only values.

use super::*;
use crate::diagnostics::io_probe::{ContextCaptureMode, ContextCaptureStage as Stage};
use crate::{
    context::{
        acquire_scoped_context_records, completion_work_item_ids,
        inputs::{captured_work_item, pending_task_input_roots, ContextInputs},
        ContextAdmissionPlan, ContextConfig, ContextHistoryPreparation, ContextSnapshot,
    },
    domain::execution_protocol::ExecutionAttemptState,
    prompt::{build_effective_prompt_from_context_snapshot, ToolPromptContext},
    runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey, InputWindowSelector, LEGACY_INPUT_WINDOW,
    },
    runtime::resident_work::{CapturedWork, WorkCaptureRequest, WorkFamily, WorkKey},
    runtime::{
        resident_task::CapturedTasks,
        task_reads::{active_task_request, context_task_request, TaskReadSnapshot},
    },
    runtime_db::{
        cached_scoped_evidence_reader::{
            CachedScopedEvidenceReader, PreviewAgentDeletingOrRetiredError, PreviewDeletionFence,
            PreviewDeletionVerdict,
        },
        context_inputs::ContextDurableRead,
        episode_snapshot::{
            load_episode_memory_snapshot_in, verify_resident_episodes_current_in,
            EpisodeMemoryLoadScope,
        },
        input_evidence_snapshot::{
            InputEvidenceLoadRequest, InputEvidenceSnapshotError, InputWindowRequest,
        },
    },
    types::TurnOwner,
};

mod preview;
use preview::{
    map_scoped_preview_read_error, ready_capture_outcome, ready_context_requires_preparation,
    resolve_preview_effective_state,
};
pub(super) use preview::{ContextToolFamilies, ContextToolPolicy};
pub(in crate::runtime) fn preview_durable_state_matches_publication(
    persisted: &Arc<AgentState>,
    published: &Arc<AgentState>,
) -> bool {
    preview::resolve_preview_effective_state(persisted, published).is_ok()
}

#[derive(Debug, thiserror::Error)]
#[error("context configuration changed during acquisition")]
struct ContextConfigurationChanged;

#[derive(Debug, thiserror::Error)]
#[error("context Work, Task or Trigger dependency changed during acquisition")]
struct ContextDependencyChanged;

#[derive(Debug, thiserror::Error)]
#[error("context preparation could not capture stable configuration and dependencies after three attempts")]
pub(super) struct ContextPreparationRetryExhausted;

struct PreparedLoadedContext {
    snapshot: ContextSnapshot,
    identity: AgentIdentityView,
    material: crate::prompt::ResourcePromptMaterial,
    tools: Option<(Vec<crate::tool::ToolSpec>, crate::tool::ApplyPatchSurface)>,
    admission_source_matches: bool,
    deletion_fence: Option<PreviewDeletionFence>,
}

enum ContextPublication<'a> {
    Ready(&'a Arc<resident_state::AgentSnapshot>),
    Reserved(&'a mut state_mutation::RuntimeMutation),
}

impl ContextPublication<'_> {
    fn root(&self) -> Result<Arc<resident_state::AgentSnapshot>> {
        match self {
            Self::Ready(root) => Ok(Arc::clone(root)),
            Self::Reserved(owner) => owner.capture_published_root(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("loaded Context requires preparation")]
enum ContextNeedsPreparation {
    Publication,
    Identity,
    Resources,
    ToolPolicy,
    SchedulerCoverage,
    Episodes,
    CompletionDelivery,
}

#[derive(Debug, thiserror::Error)]
#[error("scheduler admission publication changed")]
pub(super) struct AdmissionContextChanged;

#[derive(Default)]
struct ContextPreparationRetries {
    writers: usize,
    sources: usize,
    unstable_acquisitions: usize,
}

impl ContextPreparationRetries {
    fn after(error: &anyhow::Error) -> Self {
        Self {
            writers: usize::from(
                error.is::<crate::host::context_resources::ContextResourceWritersActive>(),
            ),
            sources: usize::from(super::resource_refresh::is_resource_preparation_conflict(
                error,
            )),
            unstable_acquisitions: usize::from(context_dependencies_changed(error)),
        }
    }
}

fn context_dependencies_changed(error: &anyhow::Error) -> bool {
    error.is::<ContextConfigurationChanged>() || error.is::<ContextDependencyChanged>()
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct ContextCaptureCheckpoint {
    pub(super) armed: AtomicBool,
    pub(super) before_resources: AtomicBool,
    pub(super) after_resources: AtomicBool,
    pub(super) reached: Notify,
    pub(super) release: Notify,
}

impl RuntimeHandle {
    pub(super) fn context_input_evidence_policy(
        &self,
    ) -> Result<(BTreeSet<InputEvidenceKey>, usize, usize)> {
        let limits = self.inner.input_evidence_budget.limits();
        let bytes = limits
            .history_per_agent_bytes
            .checked_add(limits.pending_per_agent_bytes)
            .context("input evidence byte limit overflow")?;
        Ok((
            Default::default(),
            usize::try_from(limits.record_limit)?,
            usize::try_from(bytes)?,
        ))
    }

    pub(super) async fn prepare_loaded_context_prompt(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        dispatch_turn_id: &str,
        current_input_notice: Option<holon_context::assembly::CurrentInputNotice>,
    ) -> Result<EffectivePrompt> {
        let retries = match ContextCaptureMode::Execution
            .measure_ready(
                Stage::ReadyTurnCapture,
                Box::pin(self.capture_ready_turn_context(
                    message,
                    continuation,
                    fallback_model,
                    None,
                    None,
                )),
                ready_capture_outcome,
            )
            .await
        {
            Ok(mut prepared) => {
                anyhow::ensure!(
                    prepared.snapshot.agent().current_turn_id.as_deref() == Some(dispatch_turn_id),
                    "context execution differs from the original dispatch Turn"
                );
                prepared.snapshot.current_input_notice = current_input_notice.clone();
                let prompt = self.project_loaded_context_prompt(prepared)?;
                match self.verify_prompt_deletion_fence(prompt.deletion_fence.as_ref())? {
                    PreviewDeletionVerdict::Valid => return Ok(prompt),
                    PreviewDeletionVerdict::AgentDeletingOrRetired {
                        status,
                        deleting_in_progress,
                    } => {
                        return Err(PreviewAgentDeletingOrRetiredError {
                            scope: self.inner.resources.scope.clone(),
                            status,
                            deleting_in_progress,
                        }
                        .into());
                    }
                    PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => {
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
        let mut prepared = self
            .prepare_loaded_context_snapshot(
                message,
                continuation,
                fallback_model,
                true,
                None,
                retries,
            )
            .await?;
        anyhow::ensure!(
            prepared.snapshot.agent().current_turn_id.as_deref() == Some(dispatch_turn_id),
            "context execution differs from the original dispatch Turn"
        );
        prepared.snapshot.current_input_notice = current_input_notice;
        let prompt = self.project_loaded_context_prompt(prepared)?;
        match self.verify_prompt_deletion_fence(prompt.deletion_fence.as_ref())? {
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
            PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => Err(anyhow::Error::new(
                ContextPreparationRetryExhausted,
            )
            .context(
                crate::runtime_error::RuntimeError::new(
                    crate::runtime_error::RuntimeErrorDomain::Conflict,
                    "context_preparation_retry_exhausted",
                    "Context preparation is waiting for stable configuration and dependencies",
                )
                .with_retryable(true),
            )),
        }
    }

    pub(super) async fn prepare_input_admission_tokens(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        admission: ContextAdmissionPlan<'_>,
        expected: Option<&Arc<resident_state::AgentSnapshot>>,
    ) -> Result<Option<usize>> {
        let prepared = match ContextCaptureMode::Admission
            .measure_ready(
                Stage::ReadyTurnCapture,
                Box::pin(self.capture_ready_turn_context(
                    message,
                    continuation,
                    None,
                    Some(admission),
                    expected,
                )),
                ready_capture_outcome,
            )
            .await
        {
            Ok(prepared) => prepared,
            Err(error) if ready_context_requires_preparation(&error) => {
                self.prepare_loaded_context_snapshot(
                    message,
                    continuation,
                    None,
                    false,
                    Some(admission),
                    ContextPreparationRetries::after(&error),
                )
                .await?
            }
            Err(error) => return Err(error),
        };
        if !prepared.admission_source_matches {
            return Ok(None);
        }
        Ok(Some(crate::context::input_admission_tokens_from_snapshot(
            &prepared.snapshot,
            prepared.snapshot.prepared_budget(),
        )?))
    }

    async fn prepare_loaded_context_snapshot(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        require_execution: bool,
        admission: Option<ContextAdmissionPlan<'_>>,
        mut retries: ContextPreparationRetries,
    ) -> Result<PreparedLoadedContext> {
        loop {
            if admission.is_some() {
                self.ensure_context_resources_for_claim().await?;
            } else {
                self.ensure_context_resources().await?;
            }
            match self
                .build_loaded_context_snapshot(
                    message,
                    continuation,
                    fallback_model,
                    require_execution,
                    admission,
                    retries.unstable_acquisitions,
                )
                .await
            {
                Err(error)
                    if retries.writers < 2
                        && error
                            .downcast_ref::<crate::host::context_resources::ContextResourceWritersActive>()
                            .is_some() =>
                {
                    // The failed capture has released its owner before refresh.
                    retries.writers += 1;
                    tracing::debug!(agent_id = %message.agent_id, writer_retries = retries.writers,
                        "re-entering explicit Context preparation after a resource writer raced capture");
                }
                Err(error)
                    if retries.sources
                        < super::resource_refresh::RESOURCE_SOURCE_CHANGE_REPREPARES
                        && super::resource_refresh::is_resource_preparation_conflict(&error) =>
                {
                    // The published source moved between the preparation and
                    // the capture. Re-prepare on this bounded Context
                    // preparation path instead of returning the stale source.
                    retries.sources += 1;
                    tracing::debug!(agent_id = %message.agent_id, source_changes = retries.sources,
                        "re-preparing Context after the resource source changed");
                }
                result => return result,
            }
        }
    }

    #[cfg(test)]
    #[inline(never)]
    pub(super) fn build_loaded_context_prompt<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        continuation: Option<&'a ContinuationResolution>,
        fallback_model: Option<&'a ModelRouteRef>,
        require_execution: bool,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<EffectivePrompt>> + Send + 'a>>
    {
        Box::pin(async move {
            let prepared = self
                .build_loaded_context_snapshot(
                    message,
                    continuation,
                    fallback_model,
                    require_execution,
                    None,
                    0,
                )
                .await?;
            self.project_loaded_context_prompt(prepared)
        })
    }

    #[inline(never)]
    fn build_loaded_context_snapshot<'a>(
        &'a self,
        message: &'a MessageEnvelope,
        continuation: Option<&'a ContinuationResolution>,
        fallback_model: Option<&'a ModelRouteRef>,
        require_execution: bool,
        admission: Option<ContextAdmissionPlan<'a>>,
        prior_attempts: usize,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PreparedLoadedContext>> + Send + 'a>,
    > {
        Box::pin(self.build_loaded_context_snapshot_inner(
            message,
            continuation,
            fallback_model,
            require_execution,
            admission,
            prior_attempts,
        ))
    }

    async fn build_loaded_context_snapshot_inner(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        require_execution: bool,
        admission: Option<ContextAdmissionPlan<'_>>,
        prior_attempts: usize,
    ) -> Result<PreparedLoadedContext> {
        self.await_initial_resources().await;
        for attempt in prior_attempts..3 {
            match self
                .build_loaded_context_snapshot_once(
                    message,
                    continuation,
                    fallback_model,
                    require_execution,
                    admission,
                )
                .await
            {
                Ok(prompt) => return Ok(prompt),
                Err(error) if context_dependencies_changed(&error) => {
                    tracing::debug!(agent_id = %message.agent_id, attempt = attempt + 1,
                        "retrying context acquisition after a frozen dependency changed");
                    tokio::task::yield_now().await;
                }
                Err(error)
                    if require_execution
                        && attempt < 2
                        && crate::runtime_db::is_reader_checkout_pressure(&error) =>
                {
                    // The failed acquisition released the snapshot's reservation
                    // and reader before this backoff. Rebuild only preparation.
                    tokio::time::sleep(std::time::Duration::from_millis(50 << attempt)).await;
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
    }

    async fn build_loaded_context_snapshot_once(
        &self,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        require_execution: bool,
        admission: Option<ContextAdmissionPlan<'_>>,
    ) -> Result<PreparedLoadedContext> {
        let capture_mode = if admission.is_some() {
            ContextCaptureMode::Admission
        } else if require_execution {
            ContextCaptureMode::Execution
        } else {
            ContextCaptureMode::Preview
        };
        // The reservation fences owner preparation and the final publication.
        let mut mutation = capture_mode
            .measure(Stage::OwnerAcquisition, self.begin_context_capture())
            .await?;
        let prepared = self
            .capture_loaded_context(
                ContextPublication::Reserved(&mut mutation),
                capture_mode,
                message,
                continuation,
                fallback_model,
                require_execution,
                admission,
            )
            .await?;
        drop(mutation);
        match self.verify_prompt_deletion_fence(prepared.deletion_fence.as_ref())? {
            PreviewDeletionVerdict::Valid => Ok(prepared),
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

    async fn capture_loaded_context(
        &self,
        mut publication: ContextPublication<'_>,
        capture_mode: ContextCaptureMode,
        message: &MessageEnvelope,
        continuation: Option<&ContinuationResolution>,
        fallback_model: Option<&ModelRouteRef>,
        require_execution: bool,
        admission: Option<ContextAdmissionPlan<'_>>,
    ) -> Result<PreparedLoadedContext> {
        // D3 Message writers publish the exact count with the accepted payload;
        // this consumer never repairs it by counting historical Message rows.
        // Derive from one immutable config publication, not the independently
        // updated legacy context_config cell used by provider reconfiguration.
        let config_version = self.inner.config_snapshot.load_full();
        // Complete metadata names only this binding's admitted settlements;
        // retry eligibility must not exclude still-Open CallerAdmitted facts.
        let (mandatory_roots, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let scope = &self.inner.resources.scope;
        if let Some(failure) = self.inner.runtime_db.last_input_preparation_failure(scope) {
            return Err(InputEvidenceSnapshotError::PreparationFailed {
                scope: scope.clone(),
                detail: "loaded context input domain",
                failure,
            }
            .into());
        }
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
        // Freeze Ready resources before the remaining domain preparation. Later
        // writes block new captures, while this admitted immutable read survives.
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
        let model = super::prepare_agent_model_state_for_turn(
            &config_version.model_catalog,
            &config_version.base_context_config,
            &state,
            fallback_model,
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
        if let Some(admission) = admission {
            config.prompt_budget_estimated_tokens = config
                .prompt_budget_estimated_tokens
                .min(admission.token_budget);
        }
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
        let mut work_request = context_work_capture_request(&state);
        if let Some(id) = admission.and_then(|plan| plan.work_item_id) {
            work_request
                .mandatory_roots
                .insert(WorkKey::new(WorkFamily::Work, id));
        }
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::WorkPreparation,
                    owner.prepare_owner_work_request(&work_request),
                )
                .await?;
        }
        let state = state.as_ref();
        anyhow::ensure!(state.id == message.agent_id, "context input agent mismatch");
        let workspace = self.workspace_view_from_state(state)?;
        let history_policy =
            turn::context_history_preparation(&state.id, &model.model.effective_model);
        if let ContextPublication::Reserved(owner) = &mut publication {
            capture_mode
                .measure(
                    Stage::SchedulingPreparation,
                    owner.prepare_owner_scheduling_only_request(
                        &super::resident_scheduling::SchedulingCaptureRequest::current(),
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
            .ok_or(super::resident_work::WorkReadError::IncompleteLive)?
            .capture(&work_request)?;
        drop(root);
        anyhow::ensure!(planned_work.scope == *scope, "context Work scope mismatch");
        anyhow::ensure!(
            planned_scheduling.read.state.as_ref() == state
                && planned_scheduling.read.scheduling.scope == planned_work.scope,
            "context Scheduling publication differs"
        );
        let planned_scheduling_revision = planned_scheduling.read.scheduling.revision;
        let owned_triggers = planned_scheduling.read.scheduling.clone_trigger_records()?;
        let triggers = &owned_triggers.records;
        let projection = planned_work.context_work_queue(state, triggers)?;
        let bound_work = admission
            .map(|plan| plan.work_item_id)
            .unwrap_or_else(|| {
                state
                    .current_execution_binding
                    .as_ref()
                    .and_then(|binding| binding.work_item_id.as_deref())
            })
            .map(|id| captured_work_item(&planned_work, id))
            .transpose()?
            .flatten();
        anyhow::ensure!(
            admission.and_then(|plan| plan.work_item_id).is_none() || bound_work.is_some(),
            "planned context owner is missing from the qualified Work capture"
        );
        let completion_work_ids = completion_work_item_ids(bound_work.as_ref(), &projection)?;
        // Validate policy window bounds and task settlement coverage up front
        // without hydrating closed-world ResidentInputEvidence (#6049 Stage 6).
        let _ = context_input_evidence_request_for_plan(
            state,
            (require_execution || admission.is_some()).then_some(message),
            &config,
            history_policy,
            mandatory_roots,
            record_limit,
            byte_limit,
            admission,
        )?;
        let _ = pending_task_input_roots(&planned_tasks, state, &message.id)?;
        let completion_deliveries =
            if let ContextPublication::Reserved(owner) = &mut publication {
                capture_mode
                    .measure(
                        Stage::CompletionDeliveryPreparation,
                        Box::pin(owner.prepare_owner_completion_deliveries(
                            &planned_work,
                            &completion_work_ids,
                        )),
                    )
                    .await?
            } else {
                self.ready_completion_deliveries(
                    publication.root()?.as_ref(),
                    &planned_work,
                    &completion_work_ids,
                )?
            };
        let root = publication.root()?;
        if root.token != resource_token {
            // Preparation can publish a different Work selection after resources
            // were pinned. Revalidate only the inputs to the physical observation.
            let source =
                self.context_resource_source_with_root(&root.state, &config_version, &root)?;
            if &source != observation.source() {
                return Err(ContextDependencyChanged.into());
            }
        }
        let current_work = root
            .work
            .as_ref()
            .ok_or_else(|| crate::runtime::resident_work::WorkReadError::IncompleteLive)?
            .capture(&work_request)?;
        validate_work_selection(&planned_work, &current_work)?;
        let current_tasks = capture_context_tasks(root.as_ref(), &task_request, scope)?.tasks;
        validate_task_selection(&planned_tasks, &current_tasks)?;
        let current_scheduling = root
            .scheduling
            .as_ref()
            .ok_or(super::resident_scheduling::SchedulingReadError::IncompleteLive)?;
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
        let published_state = root.state.clone();
        let resident_episodes = root.episodes.clone();
        let captured_token = root.token;
        drop(root);

        let identity =
            AgentIdentityView::from_record(&identity_record, &self.inner.default_agent_id);

        let tools = if admission.is_none() {
            let policy = match &publication {
                ContextPublication::Ready(_) => self
                    .ready_context_tool_policy(&identity_record)
                    .ok_or(ContextNeedsPreparation::ToolPolicy)?,
                ContextPublication::Reserved(_) => capture_mode
                    .measure_sync(Stage::ContextToolPolicyPreparation, || {
                        self.prepare_context_tool_policy(&identity_record)
                    })?,
            };
            Some(
                self.captured_context_tools(&published_state, fallback_model, policy)
                    .await?,
            )
        } else {
            None
        };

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

        let read_label = match capture_mode {
            ContextCaptureMode::Admission => "context.admission",
            ContextCaptureMode::Execution => "context.execution",
            ContextCaptureMode::Preview => "context.preview_loaded",
        };
        let acquisition_timer = crate::diagnostics::attribution::CONTEXT_ACQUIRE.start();
        let (records, admission_source_matches, deletion_fence) = capture_mode
            .measure_sync(Stage::ResidentCapture, || {
                self.inner
                    .runtime_db
                    .read_for_preparation_labelled(read_label, |tx| {
                        let deletion_fence = if admission.is_none() {
                            Some(PreviewDeletionFence::observe_tx(tx, scope)?)
                        } else {
                            None
                        };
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
                            super::versioned_domain::ScopeLiveness::ActiveOnly,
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
                        .with_input_budget(&self.inner.input_evidence_budget)
                        .with_reference_warning_deduper(
                            &self.inner.recent_turn_reference_warning_deduper,
                        );

                        let admission_source_matches = if admission.is_some() {
                            match reader.message_by_id(&message.id)? {
                                Some(original) => {
                                    super::input_consumption::projection::input_projection_source_matches(
                                        &original, message,
                                    )
                                }
                                None => false,
                            }
                        } else {
                            false
                        };

                        if require_execution {
                            validate_context_execution(&reader, &effective_state, message)?;
                        }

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

                        let records = acquire_scoped_context_records(
                            &reader,
                            Arc::clone(&effective_state),
                            message,
                            continuation,
                            &config,
                            history_policy,
                            episodes,
                            crate::context::ContextAcquisitionReport::default(),
                            Some(projection),
                            admission,
                        )?;
                        Ok((records, admission_source_matches, deletion_fence))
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
        anyhow::ensure!(
            publication.root()?.token == captured_token,
            "context publication changed during acquisition"
        );
        if !Arc::ptr_eq(&config_version, &self.inner.config_snapshot.load_full()) {
            return Err(ContextConfigurationChanged.into());
        }
        tracing::debug!(
            agent_id = %published_state.id,
            snapshot_id = snapshot.id(),
            publication_generation = captured_token.generation,
            resource_observation = snapshot.resources().generation,
            resource_generation = observation.generation(),
            resource_freshness = ?self.inner.resources.registry.freshness()?,
            resource_digest = %snapshot.resources().digest,
            "captured context from single-layer scoped reader"
        );
        Ok(PreparedLoadedContext {
            snapshot,
            identity,
            material: crate::prompt::ResourcePromptMaterial {
                observation,
                model: Some(model),
            },
            tools,
            admission_source_matches,
            deletion_fence,
        })
    }

    fn verify_prompt_deletion_fence(
        &self,
        fence: Option<&PreviewDeletionFence>,
    ) -> Result<PreviewDeletionVerdict> {
        let Some(fence) = fence else {
            return Ok(PreviewDeletionVerdict::Valid);
        };
        fence.verify_before_return(&self.inner.runtime_db, true)
    }

    fn project_loaded_context_prompt(
        &self,
        prepared: PreparedLoadedContext,
    ) -> Result<EffectivePrompt> {
        let PreparedLoadedContext {
            snapshot,
            identity,
            material,
            tools,
            deletion_fence,
            ..
        } = prepared;
        let observation = &material.observation;
        let loaded_agents_md =
            crate::prompt::PromptResource::observed(observation.clone(), |body| &body.guidance);
        let loaded_agent_memory =
            crate::prompt::PromptResource::observed(observation.clone(), |body| &body.memory);
        let (prompt_tools, apply_patch_surface) =
            tools.ok_or_else(|| anyhow!("admission snapshot has no execution tool selection"))?;
        let agent_home = self.agent_home();
        let mcp_usage =
            self.inner.host_bridge.as_ref().and_then(|host| {
                host.mcp_prompt_usage(&identity.agent_id, &agent_home, &prompt_tools)
            });
        let mut prompt = build_effective_prompt_from_context_snapshot(
            &snapshot,
            &snapshot.execution().execution_root,
            &agent_home,
            &identity,
            loaded_agents_md,
            loaded_agent_memory,
            &prompt_tools,
            ToolPromptContext {
                apply_patch_surface: Some(apply_patch_surface),
            },
            mcp_usage,
        )?
        .with_media_tool_defaults(&prompt_tools);
        prompt._resource_read_material = Some(material);
        prompt.deletion_fence = deletion_fence;
        Ok(prompt)
    }
}

fn capture_context_tasks(
    root: &resident_state::AgentSnapshot,
    request: &super::resident_task::TaskCaptureRequest,
    scope: &super::resident_input_evidence::InputEvidenceScope,
) -> Result<TaskReadSnapshot> {
    let tasks = root
        .tasks
        .as_ref()
        .ok_or(super::resident_task::TaskReadError::IncompleteActive)?;
    anyhow::ensure!(tasks.scope() == scope, "context Task scope differs");
    Ok(TaskReadSnapshot {
        token: root.token,
        state: root.state.clone(),
        tasks: tasks.capture(request)?,
    })
}

/// Shared with bootstrap/writers: State focus and the actual execution owner
/// are named roots; the full live/128 policy remains explicit in the request.
pub(super) fn context_work_capture_request(state: &AgentState) -> WorkCaptureRequest {
    let mut request = WorkCaptureRequest::current();
    request.mandatory_roots.extend(
        state
            .current_work_item_id
            .iter()
            .chain(
                state
                    .current_execution_binding
                    .iter()
                    .filter_map(|binding| binding.work_item_id.as_ref()),
            )
            .map(|id| WorkKey::new(WorkFamily::Work, id)),
    );
    request
}

fn validate_task_selection(planned: &CapturedTasks, captured: &CapturedTasks) -> Result<()> {
    if planned.scope != captured.scope || planned.revision != captured.revision {
        return Err(ContextDependencyChanged.into());
    }
    Ok(())
}

fn validate_work_selection(planned: &CapturedWork, captured: &CapturedWork) -> Result<()> {
    if planned.scope != captured.scope || planned.revision != captured.revision {
        return Err(ContextDependencyChanged.into());
    }
    Ok(())
}
#[cfg(test)]
fn validate_trigger_selection(
    planned: &[ExternalTriggerRecord],
    current: &[ExternalTriggerRecord],
) -> Result<()> {
    if planned != current {
        return Err(ContextDependencyChanged.into());
    }
    Ok(())
}

/// Shared by explicit preparation actors and loaded capture. It freezes only
/// policy and typed roots; it never hydrates, adopts hinted Turns or reads SQL.
pub(super) fn context_input_evidence_request(
    state: &AgentState,
    message: Option<&MessageEnvelope>,
    config: &ContextConfig,
    history: ContextHistoryPreparation,
    mandatory_roots: BTreeSet<InputEvidenceKey>,
    record_limit: usize,
    byte_limit: usize,
) -> Result<InputEvidenceLoadRequest> {
    context_input_evidence_request_for_plan(
        state,
        message,
        config,
        history,
        mandatory_roots,
        record_limit,
        byte_limit,
        None,
    )
}

fn context_input_evidence_request_for_plan(
    state: &AgentState,
    message: Option<&MessageEnvelope>,
    config: &ContextConfig,
    history: ContextHistoryPreparation,
    mut mandatory_roots: BTreeSet<InputEvidenceKey>,
    record_limit: usize,
    byte_limit: usize,
    admission: Option<ContextAdmissionPlan<'_>>,
) -> Result<InputEvidenceLoadRequest> {
    for requested in [
        config.recent_messages,
        config.recent_briefs,
        history.work_item_scoped_window,
    ] {
        if requested > LEGACY_INPUT_WINDOW {
            return Err(InputEvidenceSnapshotError::PolicyOutsideQualification {
                requested,
                maximum: LEGACY_INPUT_WINDOW,
            }
            .into());
        }
    }
    anyhow::ensure!(
        history.work_item_scoped_window > 0,
        "work-item history policy requires a positive frozen window before acquisition"
    );
    if let Some(message) = message {
        anyhow::ensure!(message.agent_id == state.id, "context input agent mismatch");
    }
    let mut recovery = false;
    if let Some(message) = message {
        mandatory_roots.insert(InputEvidenceKey::new(Family::Message, &message.id));
        if let Some((turn_id, message_id, _)) = provider_recovery::continuity_sources(message)? {
            recovery = true;
            mandatory_roots.insert(InputEvidenceKey::new(Family::Turn, turn_id));
            mandatory_roots.insert(InputEvidenceKey::new(Family::Message, message_id));
        }
        // Message.turn_id is only a preallocated/replay hint. The resident
        // loader follows the canonical assignment edge, never this raw hint.
    }
    if let Some(binding) = &state.current_execution_binding {
        mandatory_roots.insert(InputEvidenceKey::new(
            Family::Message,
            &binding.source_message_id,
        ));
        mandatory_roots.insert(InputEvidenceKey::new(Family::Turn, &binding.turn_id));
        if let Some(attempt_id) = &binding.activation_id {
            mandatory_roots.insert(InputEvidenceKey::new(Family::Attempt, attempt_id));
        }
        if let Some(work_item_id) = &binding.work_item_id {
            mandatory_roots.insert(InputEvidenceKey::new(Family::WorkExecution, work_item_id));
        }
    }
    let mut windows = vec![
        InputWindowRequest {
            selector: InputWindowSelector::GlobalTurns,
            limit: config.recent_messages + 1,
        },
        InputWindowRequest {
            selector: InputWindowSelector::RecentBriefs,
            limit: config.recent_briefs,
        },
        InputWindowRequest {
            selector: InputWindowSelector::RecentTools,
            limit: config.recent_messages,
        },
        InputWindowRequest {
            selector: InputWindowSelector::RecentTranscript,
            limit: config.recent_messages,
        },
        InputWindowRequest {
            selector: InputWindowSelector::TrustedOperator,
            limit: 1,
        },
    ];
    let work_item_id = if let Some(admission) = admission {
        admission.work_item_id
    } else if let Some(binding) = &state.current_execution_binding {
        binding.work_item_id.as_deref()
    } else if recovery {
        None
    } else {
        state.current_work_item_id.as_deref()
    };
    if let Some(work_item_id) = work_item_id {
        windows.push(InputWindowRequest {
            selector: InputWindowSelector::OwnerTurns {
                owner: TurnOwner::WorkItem {
                    work_item_id: work_item_id.to_owned(),
                },
            },
            limit: history.work_item_scoped_window + 1,
        });
    }
    Ok(InputEvidenceLoadRequest {
        query: None,
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        windows,
        mandatory_roots,
        record_limit,
        byte_limit,
    })
}

fn validate_context_execution(
    inputs: &impl ContextInputs,
    state: &AgentState,
    message: &MessageEnvelope,
) -> Result<()> {
    let binding = state
        .current_execution_binding
        .as_ref()
        .ok_or_else(|| anyhow!("context execution binding is no longer current"))?;
    anyhow::ensure!(
        binding.source_message_id == message.id
            && state.current_turn_id.as_deref() == Some(binding.turn_id.as_str()),
        "context execution input or turn changed"
    );
    let source = inputs
        .message_by_id(&binding.source_message_id)?
        .ok_or_else(|| anyhow!("context execution source Message missing"))?;
    anyhow::ensure!(
        source.agent_id == state.id && source.id == message.id,
        "context execution source Message differs from the captured binding"
    );
    let activation_id = binding
        .activation_id
        .as_ref()
        .ok_or_else(|| anyhow!("context execution has no canonical activation"))?;
    let attempt = inputs
        .execution_attempt_by_id(&state.id, activation_id)?
        .ok_or_else(|| anyhow!("context canonical activation missing"))?;
    let owner = attempt.turn_owner();
    anyhow::ensure!(
        attempt.agent_id == state.id
            && attempt.state == ExecutionAttemptState::Open
            && attempt.source_message_id.as_deref() == Some(message.id.as_str())
            && binding.owner.as_ref() == Some(&owner),
        "context canonical execution differs from the captured binding"
    );
    let turn = inputs
        .turn_by_id(&binding.turn_id)?
        .ok_or_else(|| anyhow!("context started Turn missing"))?;
    anyhow::ensure!(
        turn.agent_id == state.id
            && turn.turn_index == state.turn_index
            && turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(message.id.as_str()),
        "context started Turn differs from the captured binding"
    );
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod resource_read_tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod preview_stage3_tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod hot_context_stage6_tests;
