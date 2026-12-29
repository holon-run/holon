//! Explicit storage preparation for immutable, request-scoped context input.
//! This adapter still performs I/O; its token is not a coherent owner revision.
use super::inputs::{
    ContextHistoryAssignments, ContextHistoryBrief, ContextHistoryBriefText, ContextHistoryTool,
    ContextHistoryTranscript, ContextHistoryTurn, ContextInputs,
};
use super::resources::{ContextResourceInput, ContextResourceViews};
use super::*;
use crate::runtime::resident_state::CapturedAgentContext;
#[cfg(test)]
use crate::storage::WorkQueueReadModel;
use crate::{
    runtime::provider_recovery::ProviderRecoverySource,
    runtime_db::task_result_settlement::TaskResultSettlementRecord, types::WorkItemPlanArtifact,
};
use anyhow::Result;
use serde::Serialize;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextReadStage {
    pub name: String,
    pub logical_reads: u64,
    pub returned_records: u64,
    pub elapsed_ns: u64,
}

/// Logical adapter operations, not SQL statements, filesystem syscalls, or
/// disjoint end-to-end timings. Composite stages may include nested reads.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextAcquisitionReport {
    pub logical_reads: u64,
    pub returned_records: u64,
    pub stages: Vec<ContextReadStage>,
}

impl ContextAcquisitionReport {
    fn read<T>(
        &mut self,
        name: &str,
        read: impl FnOnce() -> Result<T>,
        count: impl FnOnce(&T) -> usize,
    ) -> Result<T> {
        let started = Instant::now();
        let value = read();
        let rows = value.as_ref().map(count).unwrap_or_default() as u64;
        self.logical_reads += 1;
        self.returned_records += rows;
        let index = self.stages.iter().position(|stage| stage.name == name);
        let stage = if let Some(index) = index {
            &mut self.stages[index]
        } else {
            self.stages.push(ContextReadStage {
                name: name.to_owned(),
                ..Default::default()
            });
            self.stages.last_mut().expect("inserted stage")
        };
        stage.logical_reads += 1;
        stage.returned_records += rows;
        stage.elapsed_ns = stage
            .elapsed_ns
            .saturating_add(started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        value
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSourceKind {
    Message,
    Turn,
    Brief,
    ToolExecution,
    Episode,
    WorkItem,
}

/// Read-only descriptor; optional metadata preserves domain meanings. The ref
/// is an alias unless the domain supplies an actual immutable version.
#[derive(Debug, Clone, Serialize)]
pub struct ContextSourceDescriptor {
    pub reference: String,
    pub kind: ContextSourceKind,
    pub agent_id: String,
    pub work_item_id: Option<String>,
    pub revision: Option<u64>,
    pub origin: Option<MessageOrigin>,
    pub authority_class: Option<AuthorityClass>,
    pub delivery_surface: Option<crate::types::MessageDeliverySurface>,
    pub admission_context: Option<crate::types::AdmissionContext>,
    /// Preserve named provenance, including opaque ids that are not runtime refs.
    pub provenance_refs: BTreeMap<String, String>,
    pub content_source: Option<crate::types::BriefContentSource>,
    pub body_digest: Option<String>,
    pub source_refs: Vec<String>,
    pub body_locator: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContextSnapshot {
    id: u64,
    pub(super) data: Arc<ContextSnapshotData>,
    pub(crate) current_input_notice: Option<holon_context::assembly::CurrentInputNotice>,
    acquisition: ContextAcquisitionReport,
    descriptors: Arc<[ContextSourceDescriptor]>,
    resources: ContextResourceObservation,
    resident_resources: Option<Arc<crate::runtime::resource_observation::ResourceObservation>>,
}
impl ContextSnapshot {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn acquisition(&self) -> &ContextAcquisitionReport {
        &self.acquisition
    }
    pub fn descriptors(&self) -> &[ContextSourceDescriptor] {
        &self.descriptors
    }
    pub(crate) fn agent(&self) -> &AgentState {
        &self.data.agent
    }
    pub(crate) fn execution(&self) -> &ExecutionSnapshot {
        &self.data.execution
    }
    pub(crate) fn current_message(&self) -> &MessageEnvelope {
        &self.data.current_message
    }
    pub(crate) fn skills(&self) -> &SkillsRuntimeView {
        self.data.skills.view()
    }
    pub(crate) fn history_policy(&self) -> ContextHistoryPreparation {
        self.data.history_policy
    }
    pub(crate) fn history_selection(&self) -> HistorySelectionMetadata {
        self.data.history_selection
    }
    pub(crate) fn prepared_budget(&self) -> usize {
        self.data.config.prompt_budget_estimated_tokens
    }
    pub(crate) fn resources(&self) -> &ContextResourceObservation {
        &self.resources
    }
    pub(crate) fn resident_resources(
        &self,
    ) -> Option<&Arc<crate::runtime::resource_observation::ResourceObservation>> {
        self.resident_resources.as_ref()
    }
}

/// Retain the original resource observation and its allocation guard together.
#[derive(Debug)]
pub(crate) enum ContextSnapshotSkills {
    Owned(Arc<SkillsRuntimeView>),
    Observed(Arc<crate::runtime::resource_observation::ResourceObservation>),
}

/// A pre-Claim budget target, never a published State, Attempt or Turn root.
#[derive(Clone, Copy)]
pub(crate) struct ContextAdmissionPlan<'a> {
    pub work_item_id: Option<&'a str>,
    pub token_budget: usize,
}

impl ContextSnapshotSkills {
    pub(crate) fn owned(skills: &SkillsRuntimeView) -> Result<Self> {
        Ok(Self::Owned(Arc::new(skills.clone())))
    }

    pub(crate) fn view(&self) -> &SkillsRuntimeView {
        match self {
            Self::Owned(skills) => skills,
            Self::Observed(observation) => &observation.body().skills,
        }
    }
}

#[derive(Debug)]
pub(super) struct ContextSnapshotData {
    pub agent: Arc<AgentState>,
    pub admission_planning: bool,
    pub execution: ExecutionSnapshot,
    pub skills: ContextSnapshotSkills,
    pub current_message: MessageEnvelope,
    pub continuation: Option<ContinuationResolution>,
    pub config: ContextConfig,
    pub history: Arc<HistorySnapshot>,
    pub history_policy: ContextHistoryPreparation,
    pub history_selection: HistorySelectionMetadata,
    pub recovery_source: Option<ProviderRecoverySource>,
    pub continuation_anchor_messages: Vec<MessageEnvelope>,
    pub active_wait_conditions: Vec<WaitConditionRecord>,
    pub episodes: Vec<Arc<ContextEpisodeRecord>>,
    pub work_queue_projection: crate::work_item_scheduling::ContextWorkQueue,
    pub current_work_item: Option<WorkItemRecord>,
    pub active_task_count: usize,
    pub active_tasks: Vec<TaskRecord>,
    pub completion_reports: BTreeMap<String, CompletionReportProjection>,
    pub resource_views: ContextResourceViews,
    pub pending_task_results: Vec<PendingTaskResult>,
    pub current_turn: Option<ContextHistoryTurn>,
    pub current_input_projection: Option<crate::types::IdleInputBatchItem>,
    pub operator_inputs: BTreeMap<String, Vec<RecoveredOperatorInput>>,
    pub pending_excluded_messages: BTreeSet<String>,
}

pub(super) type RecoveredOperatorInput = ContextHistoryMessage;

#[derive(Debug, Clone, Default)]
pub(super) struct HistorySnapshot {
    pub turn_records: Vec<ContextHistoryTurn>,
    pub messages: Vec<ContextHistoryMessage>,
    pub briefs: Vec<ContextHistoryBrief>,
    pub tools: Vec<ContextHistoryTool>,
    pub transcript: Vec<ContextHistoryTranscript>,
    pub observations: HistoryObservations,
}
impl HistorySnapshot {
    pub(super) fn captured(&self) -> holon_context::history::CapturedHistory<'_> {
        use holon_context::{history::CapturedHistory, records::CapturedRecords};
        CapturedHistory {
            observations: &self.observations,
            turn_records: CapturedRecords::new(&self.turn_records),
            messages: CapturedRecords::new(&self.messages),
            briefs: CapturedRecords::new(&self.briefs),
            tools: CapturedRecords::new(&self.tools),
            transcript: CapturedRecords::new(&self.transcript),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct HistoryObservations {
    brief_text: BTreeMap<String, ContextHistoryBriefText>,
    valid_trigger_summary: BTreeMap<String, bool>,
    message_turn_ids: ContextHistoryAssignments,
}
impl HistoryObservations {
    #[cfg(test)]
    pub(super) fn capture(
        storage: &AppStorage,
        turns: &[impl std::borrow::Borrow<TurnRecord>],
        briefs: &[BriefRecord],
        messages: &[impl std::borrow::Borrow<MessageEnvelope>],
    ) -> Self {
        // Pure formatter fixtures explicitly model assignment observations in
        // their supplied records. Production capture always uses the typed read.
        let mut message_turn_ids = messages
            .iter()
            .map(std::borrow::Borrow::<MessageEnvelope>::borrow)
            .map(|message| (message.id.clone(), message.turn_id.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut valid_trigger_summary = BTreeMap::new();
        for turn in turns {
            let turn: &TurnRecord = turn.borrow();
            let valid = match turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_ref())
            {
                Some(id) => {
                    if !message_turn_ids.contains_key(id) {
                        if let Some(message) =
                            storage.read_message_by_id(id).expect("fixture Message")
                        {
                            message_turn_ids.insert(id.clone(), message.turn_id);
                        }
                    }
                    message_turn_ids
                        .get(id)
                        .is_none_or(|assigned| turn_record_owns_object(turn, assigned.as_deref()))
                }
                None => true,
            };
            valid_trigger_summary.insert(turn.turn_id.clone(), valid);
        }
        let brief_text = briefs
            .iter()
            .map(std::borrow::Borrow::<BriefRecord>::borrow)
            .map(|brief| {
                (
                    brief.id.clone(),
                    ContextHistoryBriefText::owned(
                        resolved_brief_text_from_inputs(storage, brief)
                            .expect("fixture Brief source"),
                    ),
                )
            })
            .collect();
        Self {
            brief_text,
            valid_trigger_summary,
            message_turn_ids: message_turn_ids.into(),
        }
    }
    pub(super) fn capture_inputs(
        inputs: &impl ContextInputs,
        turns: &[impl std::borrow::Borrow<TurnRecord>],
        briefs: &[impl std::borrow::Borrow<BriefRecord>],
        messages: &[impl std::borrow::Borrow<MessageEnvelope>],
    ) -> Result<Self> {
        let brief_text = briefs
            .iter()
            .map(std::borrow::Borrow::<BriefRecord>::borrow)
            .map(|brief| Ok((brief.id.clone(), inputs.history_brief_text(brief)?)))
            .collect::<Result<_>>()?;
        let message_ids = messages
            .iter()
            .map(std::borrow::Borrow::<MessageEnvelope>::borrow)
            .map(|message| message.id.as_str())
            .chain(
                turns
                    .iter()
                    .map(std::borrow::Borrow::<TurnRecord>::borrow)
                    .flat_map(|turn| {
                        turn.input_message_ids.iter().map(String::as_str).chain(
                            turn.trigger
                                .as_ref()
                                .and_then(|trigger| trigger.message_id.as_deref()),
                        )
                    }),
            );
        let message_turn_ids = inputs.history_assignment_view(message_ids)?;
        let valid_trigger_summary = turns
            .iter()
            .map(std::borrow::Borrow::<TurnRecord>::borrow)
            .map(|record| {
                let valid = match record
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_ref())
                {
                    Some(id) => {
                        !inputs.message_exists(id)?
                            || turn_record_owns_object(
                                record,
                                message_turn_ids
                                    .get(id)
                                    .and_then(|assigned| assigned.as_deref()),
                            )
                    }
                    None => true,
                };
                Ok((record.turn_id.clone(), valid))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            brief_text,
            valid_trigger_summary,
            message_turn_ids,
        })
    }
    pub(super) fn assigned_turn_for_message(&self, id: &str) -> Option<&str> {
        self.message_turn_ids
            .get(id)
            .and_then(|assigned| assigned.as_deref())
    }
    pub(super) fn message_belongs_to_turn(&self, turn: &TurnRecord, id: &str) -> bool {
        turn_record_owns_object(turn, self.assigned_turn_for_message(id))
    }
    pub(super) fn brief_text<'a>(&'a self, brief: &'a BriefRecord) -> &'a str {
        self.brief_text
            .get(&brief.id)
            .map(ContextHistoryBriefText::as_str)
            .unwrap_or(&brief.text)
    }
    pub(super) fn trigger_summary_valid(&self, turn: &TurnRecord) -> bool {
        self.valid_trigger_summary
            .get(&turn.turn_id)
            .copied()
            .unwrap_or(false)
    }
}

impl holon_context::history::TurnHistoryObservations for HistoryObservations {
    fn message_belongs_to_turn(&self, turn: &TurnRecord, id: &str) -> bool {
        self.message_belongs_to_turn(turn, id)
    }

    fn brief_text<'a>(&'a self, brief: &'a BriefRecord) -> &'a str {
        self.brief_text(brief)
    }

    fn trigger_summary_valid(&self, turn: &TurnRecord) -> bool {
        self.trigger_summary_valid(turn)
    }
}

impl holon_context::history::ProjectionHistoryObservations for HistoryObservations {
    fn assigned_turn_for_message(&self, message_id: &str) -> Option<&str> {
        self.assigned_turn_for_message(message_id)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PendingTaskResult {
    pub record: TaskResultSettlementRecord,
    pub message: Option<super::inputs::ContextHistoryMessage>,
    pub reply: Option<super::inputs::ContextHistoryMessage>,
}

pub(crate) use holon_context::history_reprojection::{
    ContextHistoryPreparation, HistorySelectionMetadata,
};

/// Fully owned durable records. Contains no read capability, root/map or transaction.
pub(crate) struct DurableContextInputs {
    data: ContextSnapshotData,
    acquisition: ContextAcquisitionReport,
}

impl DurableContextInputs {
    /// Loaded plans are immutable values from the same stamped observation.
    pub(crate) fn observe_loaded(
        self,
        observation: Arc<crate::runtime::resource_observation::ResourceObservation>,
    ) -> Result<ContextSnapshot> {
        let mut snapshot = observe_context_resource_views(
            self,
            ContextResourceInput::Loaded(observation.clone()),
            observation.epoch(),
        )?;
        snapshot.resident_resources = Some(observation);
        Ok(snapshot)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ContextResourceObservation {
    pub generation: u64,
    pub digest: String,
}

/// Filesystem-only resource capability. Cannot query SQLite or durable records.
pub(crate) trait ContextResources {
    fn plan(&self, work_item: &WorkItemRecord) -> Result<Option<WorkItemPlanArtifact>>;
    fn observes_recorded_plans(&self) -> bool {
        false
    }
    fn notes(&self) -> Option<String>;
}

pub(crate) struct FilesystemContextResources<'a> {
    pub data_dir: &'a Path,
    pub agent_home: &'a Path,
}
impl ContextResources for FilesystemContextResources<'_> {
    fn plan(&self, item: &WorkItemRecord) -> Result<Option<WorkItemPlanArtifact>> {
        Ok(crate::work_item_plan::ensure_plan_artifact(self.data_dir, item, None).ok())
    }
    fn notes(&self) -> Option<String> {
        crate::notes_catalog::render_agent_home_notes_catalog_section(self.agent_home)
    }
}

/// Transitional adapter: sequential persistence reads do not claim the atomic
/// publication guarantee of the future AgentStateStore. Success prepares all
/// I/O dependencies used by the current renderer, including optional history.
#[allow(clippy::too_many_arguments)]
pub fn capture_context_from_storage(
    storage: &AppStorage,
    agent: &AgentState,
    execution: &ExecutionSnapshot,
    skills: &SkillsRuntimeView,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    agent_home: &Path,
) -> Result<ContextSnapshot> {
    // Preserve the legacy full acquisition span: Episode reads through resources.
    let _timer = crate::diagnostics::attribution::CONTEXT_ACQUIRE.start();
    let mut report = ContextAcquisitionReport::default();
    let episodes = report
        .read(
            "episodes",
            || storage.read_recent_context_episodes(config.recent_episode_candidates),
            Vec::len,
        )?
        .into_iter()
        .map(Arc::new)
        .collect();
    let durable = acquire_durable_context_inputs(
        storage,
        Arc::new(agent.clone()),
        Cow::Borrowed(execution),
        ContextSnapshotSkills::owned(skills)?,
        current_message,
        continuation,
        config,
        ContextHistoryPreparation::default(),
        episodes,
        report,
        None,
        None,
    )?;
    observe_context_resources(
        durable,
        &super::FilesystemContextResources {
            data_dir: storage.data_dir(),
            agent_home,
        },
        0,
    )
}

/// The caller owns the coherent SQLite snapshot and validates it against the
/// captured owner root. This function has no filesystem or publication capability.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) fn acquire_durable_context(
    inputs: &impl ContextInputs,
    agent: &AgentState,
    execution: &ExecutionSnapshot,
    skills: &SkillsRuntimeView,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    resident: &CapturedAgentContext,
) -> Result<DurableContextInputs> {
    acquire_durable_context_with_work_queue(
        inputs,
        agent,
        Cow::Borrowed(execution),
        ContextSnapshotSkills::owned(skills)?,
        current_message,
        continuation,
        config,
        history_policy,
        resident,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_durable_context_with_work_queue(
    inputs: &impl ContextInputs,
    agent: &AgentState,
    execution: Cow<'_, ExecutionSnapshot>,
    skills: ContextSnapshotSkills,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    resident: &CapturedAgentContext,
    prepared_work_queue: Option<crate::work_item_scheduling::ContextWorkQueue>,
    admission: Option<ContextAdmissionPlan<'_>>,
) -> Result<DurableContextInputs> {
    anyhow::ensure!(
        resident.state.as_ref() == agent,
        "context posture differs from captured owner publication"
    );
    anyhow::ensure!(
        resident.token.identity_incarnation > 0,
        "context capture has no durable identity"
    );
    anyhow::ensure!(
        config.recent_episode_candidates == resident.episode_candidate_limit,
        "Episode policy differs from resident capture; explicit target preparation required"
    );
    anyhow::ensure!(
        admission.is_none_or(|plan| config.prompt_budget_estimated_tokens <= plan.token_budget),
        "admission budget expansion requires a newly prepared plan"
    );
    let episodes = resident.episodes.clone();
    acquire_durable_context_inputs(
        inputs,
        resident.state.clone(),
        execution,
        skills,
        current_message,
        continuation,
        config,
        history_policy,
        episodes,
        ContextAcquisitionReport::default(),
        prepared_work_queue,
        admission,
    )
}

/// Pure SQLite-sourced context records captured inside one short `DEFERRED`
/// read transaction before attaching filesystem/runtime environment (`execution`
/// and `skills`). Holds no SQLite connection, transaction, or resident map.
pub(crate) struct ScopedContextRecords {
    agent: Arc<AgentState>,
    admission_planning: bool,
    current_message: MessageEnvelope,
    continuation: Option<ContinuationResolution>,
    config: ContextConfig,
    history: Arc<HistorySnapshot>,
    history_policy: ContextHistoryPreparation,
    history_selection: HistorySelectionMetadata,
    recovery_source: Option<ProviderRecoverySource>,
    continuation_anchor_messages: Vec<MessageEnvelope>,
    active_wait_conditions: Vec<WaitConditionRecord>,
    episodes: Vec<Arc<ContextEpisodeRecord>>,
    work_queue_projection: crate::work_item_scheduling::ContextWorkQueue,
    current_work_item: Option<WorkItemRecord>,
    active_task_count: usize,
    active_tasks: Vec<TaskRecord>,
    completion_reports: BTreeMap<String, CompletionReportProjection>,
    pending_task_results: Vec<PendingTaskResult>,
    current_turn: Option<ContextHistoryTurn>,
    current_input_projection: Option<crate::types::IdleInputBatchItem>,
    operator_inputs: BTreeMap<String, Vec<RecoveredOperatorInput>>,
    pending_excluded_messages: BTreeSet<String>,
    acquisition: ContextAcquisitionReport,
}

impl ScopedContextRecords {
    pub(crate) fn into_durable_inputs(
        self,
        execution: Cow<'_, ExecutionSnapshot>,
        skills: ContextSnapshotSkills,
    ) -> DurableContextInputs {
        DurableContextInputs {
            data: ContextSnapshotData {
                agent: self.agent,
                admission_planning: self.admission_planning,
                execution: execution.into_owned(),
                skills,
                current_message: self.current_message,
                continuation: self.continuation,
                config: self.config,
                history: self.history,
                history_policy: self.history_policy,
                history_selection: self.history_selection,
                recovery_source: self.recovery_source,
                continuation_anchor_messages: self.continuation_anchor_messages,
                active_wait_conditions: self.active_wait_conditions,
                episodes: self.episodes,
                work_queue_projection: self.work_queue_projection,
                current_work_item: self.current_work_item,
                active_task_count: self.active_task_count,
                active_tasks: self.active_tasks,
                completion_reports: self.completion_reports,
                resource_views: ContextResourceViews::default(),
                pending_task_results: self.pending_task_results,
                current_turn: self.current_turn,
                current_input_projection: self.current_input_projection,
                operator_inputs: self.operator_inputs,
                pending_excluded_messages: self.pending_excluded_messages,
            },
            acquisition: self.acquisition,
        }
    }
}

/// Acquires all SQLite-backed context records from a single-transaction
/// [`ContextInputs`] reader (e.g. [`CachedScopedEvidenceReader`]) without
/// holding `execution` or `skills` locks inside the SQLite read transaction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_scoped_context_records(
    inputs: &impl ContextInputs,
    agent: Arc<AgentState>,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    episodes: Vec<Arc<ContextEpisodeRecord>>,
    report: ContextAcquisitionReport,
    prepared_work_queue: Option<crate::work_item_scheduling::ContextWorkQueue>,
    admission: Option<ContextAdmissionPlan<'_>>,
) -> Result<ScopedContextRecords> {
    acquire_scoped_context_records_inner(
        inputs,
        agent,
        current_message,
        continuation,
        config,
        history_policy,
        episodes,
        report,
        prepared_work_queue,
        admission,
    )
}

#[allow(clippy::too_many_arguments)]
fn acquire_durable_context_inputs(
    inputs: &impl ContextInputs,
    agent: Arc<AgentState>,
    execution: Cow<'_, ExecutionSnapshot>,
    skills: ContextSnapshotSkills,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    episodes: Vec<Arc<ContextEpisodeRecord>>,
    report: ContextAcquisitionReport,
    prepared_work_queue: Option<crate::work_item_scheduling::ContextWorkQueue>,
    admission: Option<ContextAdmissionPlan<'_>>,
) -> Result<DurableContextInputs> {
    Ok(acquire_scoped_context_records_inner(
        inputs,
        agent,
        current_message,
        continuation,
        config,
        history_policy,
        episodes,
        report,
        prepared_work_queue,
        admission,
    )?
    .into_durable_inputs(execution, skills))
}

#[allow(clippy::too_many_arguments)]
fn acquire_scoped_context_records_inner(
    inputs: &impl ContextInputs,
    agent: Arc<AgentState>,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    episodes: Vec<Arc<ContextEpisodeRecord>>,
    mut report: ContextAcquisitionReport,
    prepared_work_queue: Option<crate::work_item_scheduling::ContextWorkQueue>,
    admission: Option<ContextAdmissionPlan<'_>>,
) -> Result<ScopedContextRecords> {
    anyhow::ensure!(
        history_policy.work_item_scoped_window > 0,
        "work-item history policy requires a positive frozen window before acquisition"
    );
    macro_rules! read {
        ($name:literal, $read:expr, $count:expr) => {
            report.read($name, || $read, $count)?
        };
    }
    let recovery_source = read!("recovery", inputs.recovery_source(current_message), |v| {
        usize::from(v.is_some())
    });
    let continuation_anchor_messages =
        if recovery_source.is_some() || super::is_trusted_operator_input(current_message) {
            Vec::new()
        } else {
            read!("anchor_messages", inputs.anchor_messages(), Vec::len)
        };
    let active_wait_conditions = read!("waits", inputs.active_waits(&agent.id), Vec::len)
        .into_iter()
        .filter(|condition| condition.work_item_id.is_some())
        .collect();
    let work_queue_projection = read!(
        "work_queue",
        prepared_work_queue.map_or_else(
            || inputs
                .work_queue()
                .map(crate::work_item_scheduling::ContextWorkQueue::from),
            Ok,
        ),
        |_| 0
    );
    let execution_work_item = admission
        .map(|plan| plan.work_item_id)
        .unwrap_or_else(|| {
            agent
                .current_execution_binding
                .as_ref()
                .and_then(|binding| binding.work_item_id.as_deref())
        })
        .map(|id| {
            report.read(
                "execution_work_item",
                || inputs.work_item(id),
                |v| usize::from(v.is_some()),
            )
        })
        .transpose()?
        .flatten();
    let current_work_item = if admission.is_some()
        || agent.current_execution_binding.is_some()
        || recovery_source.is_some()
    {
        execution_work_item
    } else {
        work_queue_projection.current.clone()
    };
    let (history, history_selection) = acquire_selected_history(
        inputs,
        &agent,
        current_message,
        current_work_item.as_ref(),
        config,
        history_policy,
        recovery_source.as_ref(),
        &mut report,
    )?;
    let all_active_tasks = read!("active_tasks", inputs.active_tasks(&agent.id), Vec::len);
    let active_task_count = all_active_tasks.len();
    // Canonical active_for_agent is newest-first; preserve its display slice.
    let active_tasks = all_active_tasks
        .into_iter()
        .take(ACTIVE_TASKS_CONTEXT_LIMIT)
        .collect();
    let completion_work_item_ids =
        completion_work_item_ids(current_work_item.as_ref(), &work_queue_projection)?;
    let completion_reports = read!(
        "completion_reports",
        latest_completion_report_by_work_item(inputs, &agent.id, &completion_work_item_ids),
        BTreeMap::len
    );
    let mut pending_task_results = read!(
        "pending_task_results",
        // A new Claim has no admitted settlements or started Turn yet. Keep
        // recovery evidence rooted in its actual sources, not a proposed id.
        if admission.is_some() {
            Ok(Vec::new())
        } else {
            load_pending_task_results(inputs, &agent, current_message)
        },
        Vec::len
    );
    let current_turn = match agent
        .current_turn_id
        .as_deref()
        .filter(|_| admission.is_none())
    {
        Some(id) => inputs.history_turn_by_id(id)?,
        None => None,
    };
    let input_turns = current_turn
        .as_deref()
        .into_iter()
        .chain(
            recovery_source
                .iter()
                .flat_map(|source| &source.source_turns),
        )
        .collect::<Vec<_>>();
    let live_identities = input_turns
        .iter()
        .flat_map(|turn| &turn.live_input_batches)
        .flat_map(|batch| &batch.result_identities)
        .collect::<BTreeSet<_>>();
    pending_task_results.retain(|entry| !live_identities.contains(&entry.record.result_identity));
    let pending_excluded_messages = input_turns
        .iter()
        .flat_map(|turn| {
            turn.idle_input_batch
                .iter()
                .flat_map(|batch| &batch.items)
                .chain(
                    turn.live_input_batches
                        .iter()
                        .flat_map(|batch| &batch.items),
                )
        })
        .map(|item| item.message_id.clone())
        .chain(
            recovery_source
                .iter()
                .map(|source| source.root_message.id.clone()),
        )
        .collect();
    let operator_inputs = acquire_operator_inputs(inputs, &input_turns)?;
    let current_input_projection = if admission.is_some() {
        None
    } else {
        inputs.current_input_projection(&agent.id, &current_message.id)?
    };
    Ok(ScopedContextRecords {
        agent,
        admission_planning: admission.is_some(),
        current_message: current_message.clone(),
        continuation: continuation.cloned(),
        config: config.clone(),
        history,
        history_policy,
        history_selection,
        recovery_source,
        continuation_anchor_messages,
        active_wait_conditions,
        episodes,
        work_queue_projection,
        current_work_item,
        active_task_count,
        active_tasks,
        completion_reports,
        pending_task_results,
        current_turn,
        current_input_projection,
        operator_inputs,
        pending_excluded_messages,
        acquisition: report,
    })
}

/// Runs after the read transaction has ended. Observed bytes are frozen here;
/// the caller must reject an obsolete owner/resource generation before use.
pub(crate) fn observe_context_resources(
    durable: DurableContextInputs,
    resources: &impl ContextResources,
    resource_generation: u64,
) -> Result<ContextSnapshot> {
    observe_context_resource_views(
        durable,
        ContextResourceInput::Filesystem(resources),
        resource_generation,
    )
}

fn observe_context_resource_views(
    durable: DurableContextInputs,
    resources: ContextResourceInput<'_>,
    resource_generation: u64,
) -> Result<ContextSnapshot> {
    let DurableContextInputs {
        mut data,
        acquisition: mut report,
    } = durable;
    macro_rules! read {
        ($name:literal, $read:expr, $count:expr) => {
            report.read($name, || $read, $count)?
        };
    }
    let current_work_item = data.current_work_item.as_ref();
    let work_queue_projection = &data.work_queue_projection;
    let completion_reports = &data.completion_reports;
    // Cold compatibility keeps its creation policy; loaded reads only values.
    let mut resource_views = ContextResourceViews::new(&resources);
    if let Some(item) = current_work_item {
        let artifact = read!("plan_observations", resources.plan(item), |v| {
            usize::from(v.is_some())
        });
        if let Some(artifact) = artifact {
            resource_views.insert_plan(&item.id, artifact)?;
        }
    }
    for item in candidate_items(work_queue_projection) {
        if current_work_item
            .as_ref()
            .is_some_and(|current| current.id == item.id)
            || (item.plan_artifact.is_some() && !resources.observes_recorded_plans())
            || resource_views.plan(&item.id).is_some()
        {
            continue;
        }
        if item.state == crate::types::WorkItemState::Completed
            && completion_report_for_work_item(&completion_reports, item).is_none()
        {
            continue;
        }
        let artifact = read!("plan_observations", resources.plan(item), |v| {
            usize::from(v.is_some())
        });
        if let Some(artifact) = artifact {
            resource_views.insert_plan(&item.id, artifact)?;
        }
    }
    let notes_content = read!("notes_observation", Ok(resources.notes()), |v| usize::from(
        v.is_some()
    ));

    resource_views.set_notes(notes_content);
    let digest = resource_views.digest()?;
    data.resource_views = resource_views;
    let descriptors = descriptors(&data, resources.observes_recorded_plans()).into();
    Ok(ContextSnapshot {
        id: NEXT_SNAPSHOT.fetch_add(1, Ordering::Relaxed),
        data: Arc::new(data),
        current_input_notice: None,
        acquisition: report,
        descriptors,
        resources: ContextResourceObservation {
            generation: resource_generation,
            digest,
        },
        resident_resources: None,
    })
}

/// Shared with explicit resident preparation, preserving the original bounded
/// candidate selector rather than loading every non-open Work's result body.
pub(crate) fn completion_work_item_ids(
    current_work_item: Option<&WorkItemRecord>,
    projection: &crate::work_item_scheduling::ContextWorkQueue,
) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for work in current_work_item
        .into_iter()
        .chain(projection.current.iter())
        .chain(candidate_items(projection))
    {
        if ids.contains(work.id.as_str()) {
            continue;
        }
        ids.insert(work.id.clone());
    }
    Ok(ids)
}

fn candidate_items(
    projection: &crate::work_item_scheduling::ContextWorkQueue,
) -> impl Iterator<Item = &WorkItemRecord> {
    projection
        .triggered_blocked
        .iter()
        .chain(projection.current_runnable.iter())
        .chain(projection.queued_runnable.iter())
        .chain(projection.yielded.iter())
        .chain(projection.waiting_for_operator.iter())
        .chain(projection.waiting_on_tasks.iter())
        .chain(projection.blocked.iter())
        .chain(projection.completing.iter())
        .chain(projection.completed_recent.iter())
        .map(|item| item.record())
}

pub(super) fn load_pending_task_results(
    storage: &impl ContextInputs,
    agent: &AgentState,
    current_message: &MessageEnvelope,
) -> Result<Vec<PendingTaskResult>> {
    let Some(activation_id) = agent
        .current_execution_binding
        .as_ref()
        .and_then(|binding| binding.activation_id.as_deref())
    else {
        return Ok(Vec::new());
    };
    Ok(storage
        .admitted_settlement_inputs(&agent.id, activation_id, &current_message.id, usize::MAX)?
        .into_iter()
        .map(|input| PendingTaskResult {
            record: input.record,
            message: input.message,
            reply: input.reply,
        })
        .collect())
}

fn acquire_operator_inputs(
    inputs: &impl ContextInputs,
    turns: &[&TurnRecord],
) -> Result<BTreeMap<String, Vec<RecoveredOperatorInput>>> {
    let mut recovered = BTreeMap::new();
    for turn in turns {
        let batched = turn
            .idle_input_batch
            .iter()
            .flat_map(|batch| &batch.items)
            .chain(
                turn.live_input_batches
                    .iter()
                    .flat_map(|batch| &batch.items),
            )
            .map(|item| &item.message_id)
            .collect::<BTreeSet<_>>();
        let mut projections = Vec::new();
        for id in &turn.input_message_ids {
            if batched.contains(id)
                || turn
                    .trigger
                    .as_ref()
                    .and_then(|trigger| trigger.message_id.as_ref())
                    == Some(id)
            {
                continue;
            }
            let Some(message) = inputs.history_message_by_id(id)? else {
                continue;
            };
            if message.agent_id != turn.agent_id
                || message.kind != MessageKind::OperatorPrompt
                || !super::is_trusted_operator_input(&message)
                || message.priority != crate::types::Priority::Interject
            {
                continue;
            }
            projections.push(message);
        }
        recovered.insert(turn.turn_id.clone(), projections);
    }
    Ok(recovered)
}

fn is_pre_work_item_agent_turn(turn: &TurnRecord, agent_id: &str) -> bool {
    match turn.effective_owner() {
        crate::types::TurnOwner::AgentLifecycle {
            agent_id: owner_agent,
        } => owner_agent == agent_id,
        crate::types::TurnOwner::Conversation { .. } => true,
        crate::types::TurnOwner::WorkItem { .. } | crate::types::TurnOwner::Command => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn acquire_selected_history(
    inputs: &impl ContextInputs,
    agent: &AgentState,
    current_message: &MessageEnvelope,
    current_work_item: Option<&WorkItemRecord>,
    config: &ContextConfig,
    history_policy: ContextHistoryPreparation,
    recovery_source: Option<&ProviderRecoverySource>,
    report: &mut ContextAcquisitionReport,
) -> Result<(Arc<HistorySnapshot>, HistorySelectionMetadata)> {
    macro_rules! read {
        ($name:literal, $read:expr, $count:expr) => {
            report.read($name, || $read, $count)?
        };
    }

    if let Some(work_item) = current_work_item {
        let owner = crate::types::TurnOwner::WorkItem {
            work_item_id: work_item.id.clone(),
        };
        let window_limit = history_policy.work_item_scoped_window;
        let mut turn_records = read!(
            "turns",
            inputs.history_turns(Some(&owner), &current_message.id, window_limit),
            Vec::len
        );
        if !turn_records.is_empty() {
            // Smooth 1-turn handoff right after WorkItem creation: when the
            // active WorkItem has only its creation turn so far, include the
            // immediately preceding agent-level discussion turn (turn_index - 1)
            // without bleeding across other WorkItems.
            let mut handoff_turn_id = None;
            if turn_records.len() == 1 && turn_records[0].turn_index > 1 {
                let target_turn_index = turn_records[0].turn_index - 1;
                if let Some(predecessor) = read!(
                    "handoff_turn",
                    inputs.history_pre_work_item_handoff_turn(
                        &current_message.id,
                        target_turn_index,
                        config.recent_messages,
                    ),
                    |v| usize::from(v.is_some())
                ) {
                    if predecessor.turn_id != turn_records[0].turn_id
                        && predecessor.agent_id == agent.id
                        && is_pre_work_item_agent_turn(&predecessor, &agent.id)
                    {
                        handoff_turn_id = Some(predecessor.turn_id.clone());
                        turn_records.insert(0, predecessor);
                    }
                }
            }
            for source_turn in recovery_source
                .into_iter()
                .flat_map(|source| &source.source_turns)
            {
                if !turn_records
                    .iter()
                    .any(|record| record.turn_id == source_turn.turn_id)
                {
                    turn_records.push(ContextHistoryTurn::copy_owned(source_turn)?);
                }
            }
            let (mut messages, mut briefs, mut tools) = (Vec::new(), Vec::new(), Vec::new());
            read!(
                "history_references",
                hydrate_recent_turn_references(
                    inputs,
                    &turn_records,
                    &mut messages,
                    &mut briefs,
                    &mut tools,
                ),
                |_| 0
            );
            let owned_turn_ids = turn_records
                .iter()
                .filter(|record| handoff_turn_id.as_deref() != Some(record.turn_id.as_str()))
                .map(|record| record.turn_id.clone())
                .collect::<Vec<_>>();
            let mut transcript = read!(
                "transcript",
                inputs.history_transcript_for_turns(&owned_turn_ids),
                Vec::len
            );
            if let Some(handoff_id) = handoff_turn_id.as_deref() {
                for entry in read!(
                    "handoff_transcript",
                    inputs.history_transcript_for_handoff_turn(handoff_id, config.recent_messages),
                    Vec::len
                ) {
                    if !transcript.iter().any(|existing| existing == &entry) {
                        transcript.push(entry);
                    }
                }
            }
            let observations = read!(
                "history_observations",
                HistoryObservations::capture_inputs(inputs, &turn_records, &briefs, &messages),
                |_| 0
            );
            let turns_loaded = turn_records.len();
            return Ok((
                Arc::new(HistorySnapshot {
                    turn_records,
                    messages,
                    briefs,
                    tools,
                    transcript,
                    observations,
                }),
                HistorySelectionMetadata {
                    selector: crate::projection_eval::HistorySelector::WorkItemScoped,
                    fallback_reason: None,
                    outcome: crate::projection_eval::ProjectionOutcome::Projected,
                    window_scope: "work_item_owner",
                    window_limit,
                    window_source: history_policy.window_source,
                    turns_loaded,
                },
            ));
        }
    }

    let fallback_reason = if current_work_item.is_some() {
        "no_owned_turn_records"
    } else {
        "no_current_work_item"
    };
    let mut turn_records = read!(
        "turns",
        inputs.history_turns(None, &current_message.id, config.recent_messages),
        Vec::len
    );
    for source_turn in recovery_source
        .into_iter()
        .flat_map(|source| &source.source_turns)
    {
        if !turn_records
            .iter()
            .any(|record| record.turn_id == source_turn.turn_id)
        {
            turn_records.push(ContextHistoryTurn::copy_owned(source_turn)?);
        }
    }
    let (mut messages, mut briefs, mut tools) = (Vec::new(), Vec::new(), Vec::new());
    read!(
        "history_references",
        hydrate_recent_turn_references(
            inputs,
            &turn_records,
            &mut messages,
            &mut briefs,
            &mut tools,
        ),
        |_| 0
    );
    let mut transcript = read!(
        "transcript",
        inputs.history_transcript(config.recent_messages),
        Vec::len
    );
    for source_turn in recovery_source
        .into_iter()
        .flat_map(|source| &source.source_turns)
    {
        for entry in read!(
            "recovery_transcript",
            inputs.history_transcript_for_turns(&[source_turn.turn_id.clone()]),
            Vec::len
        ) {
            if !transcript.iter().any(|existing| existing == &entry) {
                transcript.push(entry);
            }
        }
    }
    let observations = read!(
        "history_observations",
        HistoryObservations::capture_inputs(inputs, &turn_records, &briefs, &messages),
        |_| 0
    );
    let turns_loaded = turn_records.len();
    Ok((
        Arc::new(HistorySnapshot {
            turn_records,
            messages,
            briefs,
            tools,
            transcript,
            observations,
        }),
        HistorySelectionMetadata {
            selector: crate::projection_eval::HistorySelector::RecentTurns,
            fallback_reason: Some(fallback_reason),
            outcome: crate::projection_eval::ProjectionOutcome::Fallback,
            window_scope: "agent_recent",
            window_limit: config.recent_messages,
            window_source: "context_config",
            turns_loaded,
        },
    ))
}

fn descriptors(
    data: &ContextSnapshotData,
    observed_recorded_plans: bool,
) -> Vec<ContextSourceDescriptor> {
    let mut out = BTreeMap::new();
    let base = |reference: String, kind, agent_id: &str, work_item_id: Option<String>| {
        ContextSourceDescriptor {
            reference,
            kind,
            agent_id: agent_id.to_owned(),
            work_item_id,
            revision: None,
            origin: None,
            authority_class: None,
            delivery_surface: None,
            admission_context: None,
            provenance_refs: BTreeMap::new(),
            content_source: None,
            body_digest: None,
            source_refs: Vec::new(),
            body_locator: None,
        }
    };
    for message in data
        .history
        .messages
        .iter()
        .map(std::borrow::Borrow::<MessageEnvelope>::borrow)
        .chain(
            data.operator_inputs
                .values()
                .flatten()
                .map(std::borrow::Borrow::<MessageEnvelope>::borrow),
        )
        .chain(data.continuation_anchor_messages.iter())
        .chain(std::iter::once(&data.current_message))
        .chain(
            data.pending_task_results
                .iter()
                .filter_map(|entry| entry.message.as_deref()),
        )
        .chain(
            data.pending_task_results
                .iter()
                .filter_map(|entry| entry.reply.as_deref()),
        )
        .chain(
            data.recovery_source
                .iter()
                .map(|source| &source.root_message),
        )
    {
        let mut item = base(
            format!("message:{}", message.id),
            ContextSourceKind::Message,
            &message.agent_id,
            message.work_item_id.clone(),
        );
        item.origin = Some(message.origin.clone());
        item.authority_class = Some(message.authority_class);
        item.delivery_surface = message.delivery_surface;
        item.admission_context = message.admission_context;
        item.provenance_refs = message.source_refs.clone();
        item.source_refs = message
            .source_refs
            .values()
            .filter(|reference| crate::memory::refs::RuntimeRef::parse(reference).is_ok())
            .cloned()
            .collect();
        item.body_locator = Some(item.reference.clone());
        out.insert(item.reference.clone(), item);
    }
    for turn in data
        .history
        .turn_records
        .iter()
        .chain(data.current_turn.iter())
    {
        let mut item = base(
            format!("turn:{}", turn.turn_id),
            ContextSourceKind::Turn,
            &turn.agent_id,
            turn.current_work_item_id.clone(),
        );
        item.source_refs = turn
            .input_message_ids
            .iter()
            .map(|id| format!("message:{id}"))
            .chain(
                turn.produced_brief_ids
                    .iter()
                    .map(|id| format!("brief:{id}")),
            )
            .chain(
                turn.tool_execution_ids
                    .iter()
                    .map(|id| format!("tool_execution:{id}:output")),
            )
            .collect();
        out.insert(item.reference.clone(), item);
    }
    for brief in data
        .history
        .briefs
        .iter()
        .map(std::borrow::Borrow::<BriefRecord>::borrow)
        .chain(
            data.completion_reports
                .values()
                .filter_map(|report| report.source_brief.as_deref()),
        )
    {
        let mut item = base(
            format!("brief:{}", brief.id),
            ContextSourceKind::Brief,
            &brief.agent_id,
            brief.work_item_id.clone(),
        );
        item.source_refs = brief
            .related_message_id
            .iter()
            .map(|id| format!("message:{id}"))
            .collect();
        item.content_source = Some(brief.content_source.clone());
        item.body_locator = Some(item.reference.clone());
        out.insert(item.reference.clone(), item);
    }
    for tool in data.history.tools.iter() {
        let mut item = base(
            format!("tool_execution:{}:output", tool.id),
            ContextSourceKind::ToolExecution,
            &tool.agent_id,
            tool.work_item_id.clone(),
        );
        item.authority_class = Some(tool.authority_class);
        item.body_locator = Some(item.reference.clone());
        out.insert(item.reference.clone(), item);
    }
    for episode in &data.episodes {
        let mut item = base(
            format!("episode:{}", episode.id),
            ContextSourceKind::Episode,
            &episode.agent_id,
            episode.current_work_item_id.clone(),
        );
        item.source_refs = episode.source_refs.clone();
        item.body_locator = Some(item.reference.clone());
        out.insert(item.reference.clone(), item);
    }
    for work in data
        .current_work_item
        .iter()
        .chain(candidate_items(&data.work_queue_projection))
    {
        let mut item = base(
            format!("work_item:{}", work.id),
            ContextSourceKind::WorkItem,
            &work.agent_id,
            Some(work.id.clone()),
        );
        item.revision = Some(work.revision);
        item.source_refs = work
            .work_refs
            .iter()
            .map(|source| source.ref_id.clone())
            .collect();
        // A plan path is an observed mutable resource, not a new runtime namespace
        // or a promise that the historical bytes can be retrieved later.
        let plan = data.resource_views.plan(&work.id).or_else(|| {
            if observed_recorded_plans {
                None
            } else {
                work.plan_artifact.as_ref()
            }
        });
        if let Some(plan) = plan {
            item.body_locator = Some(plan.path.display().to_string());
            item.body_digest = Some(plan.hash.clone());
        }
        // Current execution's record is inserted first and owns the rendered
        // current WorkItem, even if the earlier queue observation has the same id.
        out.entry(item.reference.clone()).or_insert(item);
    }
    out.into_values().collect()
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod single_path_history_tests;

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod coherent_acquisition_tests;
