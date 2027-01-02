//! Context assembly: builds prompt sections from runtime state.
pub(crate) mod inputs;
#[cfg(test)]
use holon_context::history::render_turn_records_with_budget_from_snapshot;
use holon_context::history::{
    compare_message_recency, history_turns_without_current_input, is_trusted_operator_input,
    turn_record_owns_object,
};
use holon_context::{budget, planner, render};
mod replay_reference;
pub(crate) use budget::{estimate_section_tokens, estimate_text_tokens};
mod resources;
mod snapshot;
use inputs::{ContextHistoryBrief, ContextHistoryMessage, ContextInputs};
pub(crate) use planner::ContextPlanEvidence;
pub(crate) use planner::ContextPlanningError;
pub(crate) use planner::{ContextPlanDecision, ContextPlanOutcome, ContextPlanReason};
pub(crate) use render::message_reply_expectation_context as render_message_reply_expectation_context;
use render::sanitize_inline;
use render::tasks::{TaskInspectionSurface, ACTIVE_TASKS_CONTEXT_LIMIT};
use render::work_items::CompletionReport;
pub(crate) use render::work_items::COMPLETION_SUMMARY_CHAR_LIMIT;
use replay_reference::{classify_message_reference, MessageReferenceClass};
use resources::PlanArtifactLookup;
pub(crate) use snapshot::{
    acquire_durable_context_with_work_queue, acquire_scoped_context_records,
    completion_work_item_ids, observe_context_resources, ContextAdmissionPlan,
    ContextHistoryPreparation, ContextSnapshotSkills, FilesystemContextResources,
    HistorySelectionMetadata, PendingTaskResult,
};
pub use snapshot::{
    capture_context_from_storage, ContextAcquisitionReport, ContextReadStage, ContextSnapshot,
    ContextSourceDescriptor, ContextSourceKind,
};
use snapshot::{HistoryObservations, HistorySnapshot};

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use crate::runtime::input_consumption::projection::ProjectionView;
use crate::runtime_db::task_result_settlement::TaskResultSettlementRecord;
use render::task_results::TaskResultProjection;
pub(crate) use render::task_results::{
    pending_task_results_preview_bytes, pending_task_results_preview_measure,
    pending_task_results_preview_measure_token_units, render_pending_task_result_previews,
    PendingTaskResultPreview, PENDING_TASK_RESULT_PREVIEW_LINES,
};

use anyhow::Result;
#[cfg(test)]
use serde_json::Value;

use crate::{
    projection_eval::{ProjectionEvidenceIndex, ProjectionEvidenceRef, ProjectionOwner},
    prompt::PromptSection,
    runtime::resident_input_evidence::ToolContextProjection,
    storage::AppStorage,
    system::ExecutionSnapshot,
    tool::helpers::truncate_text,
    types::{
        AgentState, AuthorityClass, BriefRecord, ContextEpisodeRecord, ContinuationClass,
        ContinuationResolution, LiveInputBatchRecord, MessageBody, MessageEnvelope, MessageKind,
        MessageOrigin, SkillsRuntimeView, TaskRecord, TranscriptEntry, TranscriptEntryKind,
        TurnRecord, WaitConditionRecord, WorkItemRecord, WorkItemRefStatus,
    },
};

#[cfg(test)]
use crate::types::ToolExecutionRecord;
#[cfg(test)]
use holon_context::history::{
    command_task_id, render_turn_record_projection_with_transcript_from_snapshot, status_label,
    RecentTurnProjectionMode,
};

pub(crate) use holon_domain::model_values::{
    default_compaction_keep_recent_estimated_tokens, default_compaction_trigger_estimated_tokens,
    DEFAULT_PROMPT_BUDGET_ESTIMATED_TOKENS,
};

pub use holon_domain::{ContextBudgetOverrides, ContextConfig};

#[derive(Debug, Clone)]
pub struct BuiltContext {
    pub sections: Vec<PromptSection>,
    pub(crate) plan_evidence: ContextPlanEvidence,
    pub(crate) projection_evidence: ProjectionEvidenceIndex,
    pub(crate) recent_turns_reprojection: Option<RecentTurnsReprojection>,
    pub(crate) history_policy: ContextHistoryPreparation,
    pub(crate) history_selection: HistorySelectionMetadata,
    pub(crate) projection_budget: usize,
    pub(crate) recent_message_limit: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct RecentTurnsReprojection {
    history: std::sync::Arc<HistorySnapshot>,
    current_message: MessageEnvelope,
    current_work_item: Option<WorkItemRecord>,
    initial_budget: usize,
    snapshot_id: u64,
}

impl RecentTurnsReprojection {
    pub(crate) fn snapshot_id(&self) -> u64 {
        self.snapshot_id
    }

    pub(crate) fn initial_budget(&self) -> usize {
        self.initial_budget
    }

    pub(crate) fn with_initial_budget(&self, initial_budget: usize) -> Self {
        let mut reprojection = self.clone();
        reprojection.initial_budget = initial_budget;
        reprojection
    }

    pub(crate) fn turn_count(&self) -> usize {
        self.history.turn_records.len()
    }
}

pub(crate) fn reproject_recent_turns(
    reprojection: &RecentTurnsReprojection,
    budget: usize,
) -> Option<PromptSection> {
    holon_context::assembly::reproject_recent_turns(
        reprojection.history.captured(),
        &reprojection.current_message,
        reprojection.current_work_item.as_ref(),
        budget,
    )
}

pub fn build_context(
    storage: &AppStorage,
    agent: &AgentState,
    execution: &ExecutionSnapshot,
    skills: &SkillsRuntimeView,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    agent_home: &Path,
) -> Result<BuiltContext> {
    build_context_with_task_surface(
        storage,
        agent,
        execution,
        skills,
        current_message,
        continuation,
        config,
        agent_home,
        TaskInspectionSurface::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_context_with_task_surface(
    storage: &AppStorage,
    agent: &AgentState,
    execution: &ExecutionSnapshot,
    skills: &SkillsRuntimeView,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    agent_home: &Path,
    task_inspection_surface: TaskInspectionSurface,
) -> Result<BuiltContext> {
    let snapshot = capture_context_from_storage(
        storage,
        agent,
        execution,
        skills,
        current_message,
        continuation,
        config,
        agent_home,
    )?;
    build_context_from_snapshot_with_task_surface(
        &snapshot,
        config.prompt_budget_estimated_tokens,
        task_inspection_surface,
    )
}

pub fn build_context_from_snapshot(
    snapshot: &ContextSnapshot,
    budget: usize,
) -> Result<BuiltContext> {
    build_context_from_snapshot_with_task_surface(
        snapshot,
        budget,
        TaskInspectionSurface::default(),
    )
}

pub(crate) fn build_context_from_snapshot_with_task_surface(
    snapshot: &ContextSnapshot,
    budget: usize,
    task_inspection_surface: TaskInspectionSurface,
) -> Result<BuiltContext> {
    Ok(build_context_inner(snapshot, budget, false, task_inspection_surface)?.0)
}

/// Compatibility acquisition for callers without an already prepared snapshot.
#[cfg(test)]
pub(crate) fn input_admission_tokens(
    storage: &AppStorage,
    agent: &AgentState,
    execution: &ExecutionSnapshot,
    skills: &SkillsRuntimeView,
    current_message: &MessageEnvelope,
    continuation: Option<&ContinuationResolution>,
    config: &ContextConfig,
    agent_home: &Path,
) -> Result<usize> {
    let snapshot = capture_context_from_storage(
        storage,
        agent,
        execution,
        skills,
        current_message,
        continuation,
        config,
        agent_home,
    )?;
    input_admission_tokens_from_snapshot(&snapshot, config.prompt_budget_estimated_tokens)
}

/// Reserve pinned evidence before admitting a new representation, without I/O.
pub(crate) fn input_admission_tokens_from_snapshot(
    snapshot: &ContextSnapshot,
    budget: usize,
) -> Result<usize> {
    Ok(build_context_inner(snapshot, budget, true, TaskInspectionSurface::default())?.1)
}

fn build_context_inner(
    snapshot: &ContextSnapshot,
    budget: usize,
    input_admission: bool,
    task_inspection_surface: TaskInspectionSurface,
) -> Result<(BuiltContext, usize)> {
    use holon_context::assembly::{assemble_context, ContextAssemblyInput, RecoveryContext};
    use holon_context::records::CapturedRecords;

    let _timer = crate::diagnostics::attribution::CONTEXT_RENDER.start();
    let data = &snapshot.data;
    let completion_report =
        |record| completion_report_for_work_item(&data.completion_reports, record);
    let render_pending_task_results = || {
        render_pending_task_results_with_evidence_excluding(
            &data.pending_task_results,
            &data.current_message,
            &data.pending_excluded_messages,
        )
    };
    let operator_inputs = |id: &str| {
        data.operator_inputs
            .get(id)
            .map_or_else(CapturedRecords::empty, CapturedRecords::new)
    };
    let input = ContextAssemblyInput {
        admission_planning: data.admission_planning,
        config: &data.config,
        agent: &data.agent,
        execution: &data.execution,
        skills: data.skills.view(),
        current_message: &data.current_message,
        current_input_notice: snapshot.current_input_notice,
        continuation: data.continuation.as_ref(),
        recovery_source: data.recovery_source.as_ref().map(|source| RecoveryContext {
            root_message: &source.root_message,
            predecessor_attempt_id: &source.predecessor.attempt_id,
            predecessors: &source.predecessors,
            source_turns: &source.source_turns,
        }),
        continuation_anchor_messages: &data.continuation_anchor_messages,
        history: data.history.captured(),
        active_wait_conditions: &data.active_wait_conditions,
        episodes: &data.episodes,
        work_queue: &data.work_queue_projection,
        current_work_item: data.current_work_item.as_ref(),
        active_task_count: data.active_task_count,
        active_tasks: &data.active_tasks,
        task_inspection_surface,
        plan_observations: &data.resource_views,
        notes: data.resource_views.notes().map(String::as_str),
        current_turn: data.current_turn.as_deref(),
        current_input_projection: data.current_input_projection.as_ref(),
        completion_report: &completion_report,
        render_pending_task_results: &render_pending_task_results,
        operator_inputs: &operator_inputs,
        command_preview: crate::tool::helpers::command_preview,
        current_work_scheduling,
        max_active_work_refs: crate::work_item_refs::MAX_ACTIVE_WORK_REFS,
    };
    let assembly = assemble_context(&input, budget, input_admission)?;
    let recent_turns_reprojection =
        assembly
            .recent_turns_budget
            .map(|initial_budget| RecentTurnsReprojection {
                history: data.history.clone(),
                current_message: data.current_message.clone(),
                current_work_item: data.current_work_item.clone(),
                initial_budget,
                snapshot_id: snapshot.id(),
            });
    Ok((
        BuiltContext {
            sections: assembly.plan.sections,
            plan_evidence: assembly.plan.evidence,
            projection_evidence: assembly.projection_evidence,
            recent_turns_reprojection,
            history_policy: data.history_policy,
            history_selection: data.history_selection,
            projection_budget: data.config.turn_projection_budget(),
            recent_message_limit: data.config.recent_messages,
        },
        assembly.admission_tokens,
    ))
}

fn current_work_scheduling(
    work_item: &WorkItemRecord,
    active_wait_conditions: &[WaitConditionRecord],
) -> crate::work_item_scheduling::WorkItemSchedulingProjection {
    crate::work_item_scheduling::derive_work_item_scheduling(
        crate::work_item_scheduling::WorkItemSchedulingFacts {
            work_item,
            is_current: true,
            is_yielded: false,
            active_wait_conditions,
            trigger_delivery_by_id: &BTreeMap::new(),
        },
    )
}

pub(crate) const MAX_RECENT_TURN_REFERENCE_WARNING_KEYS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RecentTurnReferenceWarningKey {
    agent_id: String,
    turn_id: String,
    message_id: String,
}

#[derive(Debug, Default)]
struct RecentTurnReferenceWarningState {
    entries: HashSet<RecentTurnReferenceWarningKey>,
    order: VecDeque<RecentTurnReferenceWarningKey>,
}

/// Bounded per-resident warning deduplicator keyed by `(agent_id, turn_id, message_id)`.
/// Evicts the oldest tracked key (FIFO) once capacity is reached so resident
/// memory stays bounded without resetting active recent-turn deduplication.
#[derive(Debug)]
pub(crate) struct RecentTurnReferenceWarningDeduper {
    max_entries: usize,
    state: Mutex<RecentTurnReferenceWarningState>,
}

impl Default for RecentTurnReferenceWarningDeduper {
    fn default() -> Self {
        Self::new()
    }
}

impl RecentTurnReferenceWarningDeduper {
    pub(crate) fn new() -> Self {
        Self::with_capacity(MAX_RECENT_TURN_REFERENCE_WARNING_KEYS)
    }

    pub(crate) fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries,
            state: Mutex::new(RecentTurnReferenceWarningState::default()),
        }
    }

    pub(crate) fn should_emit(&self, agent_id: &str, turn_id: &str, message_id: &str) -> bool {
        if self.max_entries == 0 {
            return true;
        }
        let key = RecentTurnReferenceWarningKey {
            agent_id: agent_id.to_owned(),
            turn_id: turn_id.to_owned(),
            message_id: message_id.to_owned(),
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.entries.contains(&key) {
            return false;
        }
        while state.entries.len() >= self.max_entries {
            if let Some(oldest) = state.order.pop_front() {
                state.entries.remove(&oldest);
            } else {
                break;
            }
        }
        state.entries.insert(key.clone());
        state.order.push_back(key);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }
}

fn should_emit_reference_warning(
    storage: &impl ContextInputs,
    agent_id: &str,
    turn_id: &str,
    message_id: &str,
) -> bool {
    storage
        .reference_warning_deduper()
        .is_none_or(|deduper| deduper.should_emit(agent_id, turn_id, message_id))
}

fn hydrate_recent_turn_references(
    storage: &impl ContextInputs,
    turn_records: &[impl std::borrow::Borrow<TurnRecord>],
    messages: &mut Vec<ContextHistoryMessage>,
    briefs: &mut Vec<ContextHistoryBrief>,
    tools: &mut Vec<inputs::ContextHistoryTool>,
) -> Result<()> {
    let mut message_ids = messages
        .iter()
        .map(std::borrow::Borrow::<MessageEnvelope>::borrow)
        .map(|message| message.id.clone())
        .collect::<BTreeSet<_>>();
    let mut brief_ids = briefs
        .iter()
        .map(std::borrow::Borrow::<BriefRecord>::borrow)
        .map(|brief| brief.id.clone())
        .collect::<BTreeSet<_>>();
    let mut tool_ids = tools
        .iter()
        .map(|tool| tool.id.clone())
        .collect::<BTreeSet<_>>();
    let mut diagnosed_references = BTreeSet::new();

    for record in turn_records {
        let record: &TurnRecord = record.borrow();
        let trigger_message_id = record
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_ref());
        for (message_id, reference_kind) in record
            .input_message_ids
            .iter()
            .map(|id| (id, "input"))
            .chain(trigger_message_id.map(|id| (id, "trigger")))
        {
            if message_ids.contains(message_id)
                || !diagnosed_references.insert((record.turn_id.as_str(), message_id.as_str()))
            {
                continue;
            }
            if let Some(message) = storage.history_message_by_id(message_id)? {
                match classify_message_reference(storage, record, &message)? {
                    MessageReferenceClass::OwnedByTurn => {
                        message_ids.insert(message.id.clone());
                        messages.push(message);
                    }
                    MessageReferenceClass::VerifiedReplayReference => {
                        tracing::debug!(
                            turn_id = %crate::runtime_error::safe_runtime_evidence_id(&record.turn_id),
                            message_id = %crate::runtime_error::safe_runtime_evidence_id(message_id),
                            object_turn_id = ?message.turn_id.as_deref()
                                .map(crate::runtime_error::safe_runtime_evidence_id),
                            reference_kind,
                            reference_class = "verified_replay_reference",
                            "recent_turns ignored verified historical replay message reference"
                        );
                    }
                    MessageReferenceClass::InterruptedSupersededReference => {
                        tracing::debug!(
                            turn_id = %crate::runtime_error::safe_runtime_evidence_id(&record.turn_id),
                            message_id = %crate::runtime_error::safe_runtime_evidence_id(message_id),
                            object_turn_id = ?message.turn_id.as_deref()
                                .map(crate::runtime_error::safe_runtime_evidence_id),
                            reference_kind,
                            reference_class = "interrupted_superseded_reference",
                            "recent_turns ignored superseded interrupted-turn message reference"
                        );
                    }
                    MessageReferenceClass::ForeignOrUnverifiableReference => {
                        if should_emit_reference_warning(
                            storage,
                            &record.agent_id,
                            &record.turn_id,
                            message_id,
                        ) {
                            tracing::warn!(
                                turn_id = %crate::runtime_error::safe_runtime_evidence_id(&record.turn_id),
                                message_id = %crate::runtime_error::safe_runtime_evidence_id(message_id),
                                object_turn_id = ?message.turn_id.as_deref()
                                    .map(crate::runtime_error::safe_runtime_evidence_id),
                                reference_kind,
                                reference_class = "foreign_or_unverifiable_reference",
                                "recent_turns ignored foreign or unverifiable cross-turn message reference"
                            );
                        }
                    }
                }
            } else if should_emit_reference_warning(
                storage,
                &record.agent_id,
                &record.turn_id,
                message_id,
            ) {
                tracing::warn!(
                    turn_id = %crate::runtime_error::safe_runtime_evidence_id(&record.turn_id),
                    message_id = %crate::runtime_error::safe_runtime_evidence_id(message_id),
                    reference_kind,
                    reference_class = "foreign_or_unverifiable_reference",
                    "recent_turns turn record references missing message"
                );
            }
        }

        for brief_id in &record.produced_brief_ids {
            if brief_ids.contains(brief_id) {
                continue;
            }
            if let Some(brief) = storage.history_brief_by_id(brief_id)? {
                if turn_record_owns_object(record, brief.turn_id.as_deref()) {
                    brief_ids.insert(brief.id.clone());
                    briefs.push(brief);
                } else {
                    tracing::warn!(
                        turn_id = %record.turn_id,
                        brief_id = %brief_id,
                        object_turn_id = ?brief.turn_id,
                        "recent_turns ignored cross-turn brief reference"
                    );
                }
            } else {
                tracing::warn!(
                    turn_id = %record.turn_id,
                    brief_id = %brief_id,
                    "recent_turns turn record references missing brief"
                );
            }
        }

        for tool_id in &record.tool_execution_ids {
            if tool_ids.contains(tool_id) {
                continue;
            }
            if let Some(tool) = storage.history_tool_by_id(tool_id)? {
                if turn_record_owns_object(record, tool.turn_id.as_deref()) {
                    tool_ids.insert(tool.id.clone());
                    tools.push(tool);
                } else {
                    tracing::warn!(
                        turn_id = %record.turn_id,
                        tool_id = %tool_id,
                        object_turn_id = ?tool.turn_id,
                        "recent_turns ignored cross-turn tool execution reference"
                    );
                }
            } else {
                tracing::warn!(
                    turn_id = %record.turn_id,
                    tool_id = %tool_id,
                    "recent_turns turn record references missing tool execution"
                );
            }
        }
    }

    messages.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    briefs.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    tools.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });

    Ok(())
}

#[cfg(test)]
pub(crate) fn render_pending_task_results_from_snapshot(
    pending: &[PendingTaskResult],
    current_message: &MessageEnvelope,
) -> Option<String> {
    render_pending_task_results_excluding(pending, current_message, &BTreeSet::new())
}

fn render_pending_task_results_excluding(
    pending: &[PendingTaskResult],
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
) -> Option<String> {
    render_pending_task_results_with_evidence_excluding(pending, current_message, excluded_messages)
        .map(|rendered| rendered.content)
}

fn render_pending_task_results_with_evidence_excluding(
    pending: &[PendingTaskResult],
    current_message: &MessageEnvelope,
    excluded_messages: &BTreeSet<String>,
) -> Option<render::task_results::RenderedPendingTaskResults> {
    if pending.is_empty() {
        return None;
    }
    let previews = pending
        .iter()
        .map(|entry| {
            pending_task_result_preview(
                &entry.record,
                entry.message.as_deref(),
                entry.reply.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    render::task_results::render_pending_task_result_previews_with_evidence(
        previews.iter(),
        current_message,
        excluded_messages,
    )
}

use render::task_results::task_result_header;
pub(crate) use render::task_results::{
    pending_settlement_preview as pending_task_result_preview,
    pending_settlement_preview_with_projections as pending_task_result_preview_with_projections,
};

pub(crate) fn pending_task_results_preview_measure_token_units_with_projection_views<'a>(
    pending: impl Iterator<Item = &'a PendingTaskResultPreview> + Clone,
    current_message: &MessageEnvelope,
    candidate: &TaskResultSettlementRecord,
    source_projection: ProjectionView<'_>,
    reply_projection: Option<ProjectionView<'_>>,
) -> (usize, u64) {
    render::task_results::measure_with_projected_result_token_units(
        pending,
        current_message,
        task_result_header(candidate),
        TaskResultProjection {
            message_id: source_projection.message_id,
            rendered: &source_projection.rendered,
        },
        reply_projection.as_ref().map(|reply| TaskResultProjection {
            message_id: reply.message_id,
            rendered: &reply.rendered,
        }),
    )
}

fn completion_report_for_work_item<'a>(
    completion_reports: &'a BTreeMap<String, CompletionReportProjection>,
    record: &'a WorkItemRecord,
) -> Option<CompletionReport<'a>> {
    if let Some(report) = completion_reports.get(&record.id) {
        return Some(CompletionReport {
            text: &report.text,
            brief_id: report.brief_id.as_deref(),
        });
    }
    record
        .result_summary
        .as_deref()
        .filter(|text| !text.is_empty())
        .map(|text| CompletionReport {
            text,
            brief_id: None,
        })
}

#[derive(Debug, Clone)]
struct CompletionReportProjection {
    text: String,
    brief_id: Option<String>,
    source_brief: Option<ContextHistoryBrief>,
}

fn latest_completion_report_by_work_item(
    inputs: &impl ContextInputs,
    agent_id: &str,
    work_item_ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, CompletionReportProjection>> {
    let mut summaries = BTreeMap::new();
    for work_item_id in work_item_ids {
        if let Some(input) = inputs.latest_completion_brief_for_work_item(work_item_id)? {
            anyhow::ensure!(
                input.brief.agent_id == agent_id
                    && input.brief.work_item_id.as_deref() == Some(work_item_id),
                "completion report scope mismatch"
            );
            let text = resolved_brief_text_from_values(
                &input.brief,
                input.content_source.as_deref(),
                input.source_message.as_deref(),
            )?;
            let brief = inputs.completion_brief_source(input)?;
            summaries.insert(
                work_item_id.clone(),
                CompletionReportProjection {
                    text,
                    brief_id: Some(brief.id.clone()),
                    source_brief: Some(brief),
                },
            );
        }
    }
    let missing = work_item_ids
        .iter()
        .filter(|id| !summaries.contains_key(*id))
        .map(String::as_str);
    let deliveries = inputs.completion_delivery_summaries(agent_id, missing)?;
    for (work_item_id, text) in deliveries.into_iter().rev() {
        if !work_item_ids.contains(&work_item_id) {
            continue;
        }
        summaries
            .entry(work_item_id)
            .or_insert_with(|| CompletionReportProjection {
                text,
                brief_id: None,
                source_brief: None,
            });
    }
    Ok(summaries)
}

#[cfg(test)]
fn resolved_brief_text_from_inputs(
    inputs: &impl ContextInputs,
    brief: &BriefRecord,
) -> Result<String> {
    inputs.resolved_brief_text(brief)
}

fn resolved_brief_text_from_owned_inputs(
    inputs: &(impl ContextInputs + ?Sized),
    brief: &BriefRecord,
) -> Result<String> {
    let crate::types::BriefContentSource::TranscriptEntry { entry_id, .. } = &brief.content_source
    else {
        return resolved_brief_text_from_values(brief, None, None);
    };
    let entry = inputs.transcript_by_id(entry_id)?;
    let message = match &entry {
        Some(entry) if entry.kind == TranscriptEntryKind::IncomingMessage => entry
            .related_message_id
            .as_deref()
            .map(|id| inputs.message_by_id(id))
            .transpose()?
            .flatten(),
        _ => None,
    };
    resolved_brief_text_from_values(brief, entry.as_ref(), message.as_ref())
}

/// Explicitly missing/pruned source keeps the persisted Brief fallback. An
/// unprepared source is an acquisition error, never silently treated as absent.
fn resolved_brief_text_from_values(
    brief: &BriefRecord,
    entry: Option<&TranscriptEntry>,
    message: Option<&MessageEnvelope>,
) -> Result<String> {
    let resolved = if let Some(entry) = entry {
        if entry.kind == TranscriptEntryKind::IncomingMessage {
            if let Some(message) = message {
                let text = match &message.body {
                    MessageBody::Text { text } | MessageBody::Brief { text, .. } => {
                        if text.trim().is_empty() {
                            None
                        } else {
                            Some(text.clone())
                        }
                    }
                    MessageBody::Json { value } => serde_json::to_string(value).ok(),
                };
                return match text {
                    Some(text) => Ok(text),
                    None => resolved_brief_text_from_values(brief, None, None),
                };
            }
        }
        crate::object_resolver::transcript_text_projection(entry).map(|p| p.into_text())
    } else {
        None
    };
    match resolved {
        Some(text) => Ok(text),
        None => Ok(brief.text.clone()),
    }
}

#[cfg(test)]
fn legacy_command_output_refs(
    record: &ToolExecutionRecord,
    batch_item_index: Option<usize>,
) -> String {
    let output = match (record.tool_name.as_str(), batch_item_index) {
        ("ExecCommand", None) => tool_result_payload(record),
        ("ExecCommandBatch", Some(index)) => match tool_result_payload(record)
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| items.get(index.saturating_sub(1)))
        {
            Some(item) => item.get("result").unwrap_or(item),
            None => return String::new(),
        },
        _ => return String::new(),
    };
    let has_output_evidence = [
        "stdout_preview",
        "stderr_preview",
        "initial_output_preview",
        "stdout_artifact",
        "stderr_artifact",
    ]
    .iter()
    .any(|key| output.get(key).is_some());
    if !has_output_evidence {
        return String::new();
    }
    format!(
        " stdout_ref={} stderr_ref={} output_ref={}",
        crate::tool::helpers::command_output_source_ref(&record.id, batch_item_index, "stdout"),
        crate::tool::helpers::command_output_source_ref(&record.id, batch_item_index, "stderr"),
        crate::tool::helpers::command_output_source_ref(&record.id, batch_item_index, "output")
    )
}

#[cfg(test)]
fn tool_result_payload(record: &ToolExecutionRecord) -> &Value {
    record
        .output
        .get("result")
        .or_else(|| {
            record
                .output
                .get("envelope")
                .and_then(|value| value.get("result"))
        })
        .unwrap_or(&record.output)
}

#[cfg(test)]
#[derive(Default)]
struct BatchItemCounts {
    succeeded: usize,
    failed: usize,
    promoted: usize,
    unknown: usize,
}

#[cfg(test)]
fn legacy_batch_item_counts(record: &ToolExecutionRecord) -> BatchItemCounts {
    let total = record
        .input
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or_default();
    let mut counts = BatchItemCounts::default();
    let Some(items) = tool_result_payload(record)
        .get("items")
        .and_then(Value::as_array)
    else {
        counts.unknown = total;
        return counts;
    };
    for item in items.iter().take(total) {
        let result = item.get("result").unwrap_or(item);
        match result.get("disposition").and_then(Value::as_str) {
            Some("promoted_to_task" | "already_running") => counts.promoted += 1,
            _ => {
                let status = result
                    .get("exit_status")
                    .or_else(|| result.get("exit_code"))
                    .and_then(Value::as_i64);
                match status {
                    Some(0) => counts.succeeded += 1,
                    Some(_) => counts.failed += 1,
                    None => counts.unknown += 1,
                }
            }
        }
    }
    counts.unknown += total.saturating_sub(items.len());
    counts
}

#[cfg(test)]
fn trust_label(authority_class: &AuthorityClass) -> &'static str {
    match authority_class {
        AuthorityClass::OperatorInstruction => "trusted_operator",
        AuthorityClass::RuntimeInstruction => "trusted_system",
        AuthorityClass::IntegrationSignal => "trusted_integration",
        AuthorityClass::ExternalEvidence => "untrusted_external",
    }
}

#[cfg(test)]
fn render_recent_tool_execution(record: &ToolExecutionRecord) -> String {
    let projection = crate::runtime::resident_input_evidence::project_tool_record(record)
        .expect("valid fixture tool projection");
    let prefix = format!(
        "- [{}][{}] {} {}",
        trust_label(&record.authority_class),
        status_label(&record.status),
        record.tool_name,
        record.summary
    );
    match record.tool_name.as_str() {
        "ExecCommand" => record
            .input
            .get("cmd")
            .and_then(Value::as_str)
            .map(|cmd| {
                format!(
                    "{prefix} tool_execution_id={} cmd_ref={}{}{} cmd_preview={}",
                    record.id,
                    crate::tool::helpers::command_receipt_source_ref(&record.id, None),
                    legacy_command_output_refs(record, None),
                    command_task_id(&projection)
                        .map(|task_id| format!(" task_id={}", sanitize_inline(task_id)))
                        .unwrap_or_default(),
                    crate::tool::helpers::command_preview(cmd)
                )
            })
            .unwrap_or_else(|| format!("{prefix} tool_execution_id={}", record.id)),
        "ExecCommandBatch" => {
            let Some(items) = record.input.get("items").and_then(Value::as_array) else {
                return format!("{prefix} tool_execution_id={}", record.id);
            };
            let counts = legacy_batch_item_counts(record);
            let refs = items
                .iter()
                .enumerate()
                .filter_map(|(offset, item)| {
                    let cmd = item.get("cmd").and_then(Value::as_str)?;
                    let index = offset + 1;
                    Some(format!(
                        "{{index={index}, cmd_ref={},{} cmd_preview={}}}",
                        crate::tool::helpers::command_receipt_source_ref(&record.id, Some(index)),
                        legacy_command_output_refs(record, Some(index)),
                        crate::tool::helpers::command_preview(cmd)
                    ))
                })
                .collect::<Vec<_>>();
            if refs.is_empty() {
                prefix
            } else {
                format!(
                    "{prefix} tool_execution_id={} batch_items={} succeeded={} failed={} promoted={} unknown={} batch_cmds=[{}]",
                    record.id,
                    items.len(),
                    counts.succeeded,
                    counts.failed,
                    counts.promoted,
                    counts.unknown,
                    refs.join(", ")
                )
            }
        }
        _ => format!("{prefix} tool_execution_id={}", record.id),
    }
}

#[cfg(test)]
fn render_budgeted_lines(heading: &str, lines: Vec<String>, budget: usize) -> Option<String> {
    if lines.is_empty() {
        return None;
    }

    let mut selected = Vec::new();
    let mut used = estimate_text_tokens(heading) + 1;
    for line in lines.into_iter().rev() {
        let cost = estimate_text_tokens(&line);
        if used + cost > budget {
            break;
        }
        used += cost;
        selected.push(line);
    }

    if selected.is_empty() {
        return None;
    }

    selected.reverse();
    Some(format!("{heading}\n{}", selected.join("\n")))
}

#[cfg(test)]
fn render_turn_record_projection_with_transcript(
    storage: &AppStorage,
    record: &TurnRecord,
    messages: &[impl std::borrow::Borrow<MessageEnvelope>],
    briefs: &[BriefRecord],
    tools: &[ToolExecutionRecord],
    transcript: &[TranscriptEntry],
    continuation: Option<&MessageEnvelope>,
    mode: RecentTurnProjectionMode,
    budget: usize,
) -> Option<String> {
    let tools = tools
        .iter()
        .map(crate::runtime::resident_input_evidence::project_tool_record)
        .collect::<Result<Vec<_>>>()
        .expect("valid fixture tool projections");
    let observations =
        HistoryObservations::capture(storage, std::slice::from_ref(record), briefs, messages);
    render_turn_record_projection_with_transcript_from_snapshot(
        &observations,
        record,
        messages,
        briefs,
        &tools,
        transcript,
        continuation,
        mode,
        budget,
    )
}

#[cfg(test)]
pub(crate) fn render_pending_task_result_records(
    storage: &AppStorage,
    message: &MessageEnvelope,
    records: &[crate::runtime_db::TaskResultSettlementRecord],
) -> Result<Option<String>> {
    let mut identities = BTreeSet::new();
    let pending = records
        .iter()
        .filter(|record| {
            record.message_id != message.id && identities.insert(&record.result_identity)
        })
        .map(|record| {
            let original = storage.read_message_by_id(&record.message_id)?;
            let reply = original
                .as_ref()
                .and_then(crate::wake_contract::agent_message_reply_reference)
                .map(|id| storage.read_message_by_id(id))
                .transpose()?
                .flatten();
            Ok(PendingTaskResult {
                record: record.clone(),
                message: original
                    .map(inputs::ContextHistoryMessage::owned)
                    .transpose()?,
                reply: reply
                    .map(inputs::ContextHistoryMessage::owned)
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(render_pending_task_results_from_snapshot(&pending, message))
}

#[cfg(test)]
pub(crate) fn render_pending_task_results(
    storage: &AppStorage,
    agent: &AgentState,
    message: &MessageEnvelope,
) -> Result<Option<String>> {
    let current_turn = agent
        .current_turn_id
        .as_deref()
        .map(|id| storage.read_turn_by_id(id))
        .transpose()?
        .flatten();
    let mut pending = snapshot::load_pending_task_results(storage, agent, message)?;
    let live_identities = current_turn
        .iter()
        .flat_map(|turn| &turn.live_input_batches)
        .flat_map(|batch| &batch.result_identities)
        .collect::<BTreeSet<_>>();
    pending.retain(|entry| !live_identities.contains(&entry.record.result_identity));
    let excluded = current_turn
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
        .collect();
    Ok(render_pending_task_results_excluding(
        &pending, message, &excluded,
    ))
}
#[cfg(test)]
mod tests;
