//! Prompt assembly over an already qualified, captured view.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use holon_domain::{
    execution_protocol::ExecutionAttempt, execution_types::ExecutionSnapshot,
    work_item_scheduling::WorkItemSchedulingProjection, AgentState, ContextConfig,
    ContextEpisodeRecord, ContinuationResolution, IdleInputBatchItem, LiveInputBatchRecord,
    MessageEnvelope, SkillsRuntimeView, TaskRecord, TurnRecord, WaitConditionRecord,
    WorkItemRecord, WorkItemRefStatus,
};
use holon_system::execution_policy_summary_lines;

use crate::{
    budget::estimate_section_tokens,
    episodes::{
        recent_turn_window_start, select_and_render_relevant_episode_memory_section,
        RenderedEpisodeBlockEvidence,
    },
    history::{
        compare_message_recency, latest_trusted_operator_input, render_captured_turns,
        CapturedHistory,
    },
    planner::{
        plan_context_with_budget_fallback, ContextBudgetFallback, ContextCandidate,
        ContextCandidatePolicy, ContextPlan, ContextPlanOutcome, DropTier, RetentionPriority,
    },
    projection_eval::{
        ProjectionEvidenceIndex, ProjectionEvidenceRef, ProjectionEvidenceRole, ProjectionOwner,
    },
    records::CapturedRecords,
    render::{
        continuation::{
            continuation_context, render_continuation_anchor_with_decision,
            render_message_body_for_anchor, render_wake_hint_context, RenderedContinuationAnchor,
        },
        input_batches::{render_batch, BATCH_HEADER},
        message_body_text, message_header, render_current_input_section, section,
        task_results::{PendingTaskResultEvidence, RenderedPendingTaskResults},
        tasks::{
            render_active_tasks_with_evidence, RenderedActiveTaskEvidence, TaskInspectionSurface,
        },
        turn_section,
        work_items::{
            render_compact_current_work_item, render_current_work_item, render_current_work_refs,
            render_empty_current_work_item, render_work_item_candidates_with_evidence,
            CompletionReport, ContextWorkQueue, PlanArtifactLookup,
            RenderedWorkItemCandidateEvidence,
        },
    },
    PromptSection,
};

type OperatorInputLookup<'a> = dyn Fn(&str) -> CapturedRecords<'a, MessageEnvelope> + 'a;

/// The renderer can only borrow captured data. The callbacks adapt already
/// captured views or format values using the caller's existing policies.
#[derive(Debug, Clone, Copy)]
pub enum CurrentInputNotice {
    StructuredLinkUnavailable,
}

impl CurrentInputNotice {
    pub fn render(self) -> &'static str {
        match self {
            Self::StructuredLinkUnavailable => {
                "Runtime notice: structured_link_unavailable (plain delivery; no linked action was authorized)"
            }
        }
    }
}

pub struct ContextAssemblyInput<'a> {
    pub admission_planning: bool,
    pub config: &'a ContextConfig,
    pub agent: &'a AgentState,
    pub execution: &'a ExecutionSnapshot,
    pub skills: &'a SkillsRuntimeView,
    pub current_message: &'a MessageEnvelope,
    pub current_input_notice: Option<CurrentInputNotice>,
    pub continuation: Option<&'a ContinuationResolution>,
    pub recovery_source: Option<RecoveryContext<'a>>,
    pub continuation_anchor_messages: &'a [MessageEnvelope],
    pub history: CapturedHistory<'a>,
    pub active_wait_conditions: &'a [WaitConditionRecord],
    pub episodes: &'a [std::sync::Arc<ContextEpisodeRecord>],
    pub work_queue: &'a ContextWorkQueue,
    pub current_work_item: Option<&'a WorkItemRecord>,
    pub active_task_count: usize,
    pub active_tasks: &'a [TaskRecord],
    pub task_inspection_surface: TaskInspectionSurface,
    pub plan_observations: &'a dyn PlanArtifactLookup,
    pub notes: Option<&'a str>,
    pub current_turn: Option<&'a TurnRecord>,
    pub current_input_projection: Option<&'a IdleInputBatchItem>,
    pub completion_report: &'a dyn Fn(&'a WorkItemRecord) -> Option<CompletionReport<'a>>,
    pub render_pending_task_results: &'a dyn Fn() -> Option<RenderedPendingTaskResults>,
    pub operator_inputs: &'a OperatorInputLookup<'a>,
    pub command_preview: fn(&str) -> String,
    pub current_work_scheduling:
        fn(&WorkItemRecord, &[WaitConditionRecord]) -> WorkItemSchedulingProjection,
    pub max_active_work_refs: usize,
}

#[derive(Clone, Copy)]
pub struct RecoveryContext<'a> {
    pub root_message: &'a MessageEnvelope,
    pub predecessor_attempt_id: &'a str,
    pub predecessors: &'a [ExecutionAttempt],
    pub source_turns: &'a [TurnRecord],
}

impl RecoveryContext<'_> {
    fn source_turn(&self) -> &TurnRecord {
        self.source_turns
            .last()
            .expect("validated provider recovery lineage is nonempty")
    }
}

#[derive(Debug)]
pub struct ContextAssembly {
    pub plan: ContextPlan,
    pub projection_evidence: ProjectionEvidenceIndex,
    pub recent_turns_budget: Option<usize>,
    pub admission_tokens: usize,
}

/// Assemble a Prompt from the observations already captured by the runtime.
pub fn assemble_context(
    data: &ContextAssemblyInput<'_>,
    budget: usize,
    input_admission: bool,
) -> Result<ContextAssembly> {
    anyhow::ensure!(
        input_admission || !data.admission_planning,
        "admission planning snapshots cannot be used as an execution prompt"
    );
    anyhow::ensure!(
        budget <= data.config.prompt_budget_estimated_tokens,
        "context budget expansion requires a newly prepared snapshot"
    );
    let mut config = data.config.clone();
    config.prompt_budget_estimated_tokens = budget;
    let config = &config;
    let agent = data.agent;
    let execution = data.execution;
    let skills = data.skills;
    let current_message = data.current_message;
    let continuation = data.continuation;
    let recovery_source = data.recovery_source;
    let continuation_anchor_messages = data.continuation_anchor_messages;
    let continuation_anchor_operator =
        latest_trusted_operator_input(continuation_anchor_messages, current_message);
    let CapturedHistory {
        turn_records,
        messages,
        briefs,
        tools,
        transcript,
        observations,
    } = data.history;
    let active_wait_conditions = data.active_wait_conditions;
    let episodes = data.episodes;
    let work_queue_projection = data.work_queue;
    let current_work_item = data.current_work_item;
    let active_task_count = data.active_task_count;
    let active_tasks = data.active_tasks;
    let plan_observations = data.plan_observations;
    let notes_content = data.notes;
    let current_turn = data.current_turn;
    let mut seen_messages: BTreeSet<_> = recovery_source
        .iter()
        .map(|source| source.root_message.id.clone())
        .collect();
    let mut candidates = Vec::new();
    candidates.push(context_candidate(
        section("agent", format!("Agent id: {}", agent.id)),
        None,
        false,
    ));
    if let Some(notice) = agent.projection_recovery_notice.as_ref().filter(|_| {
        agent.active_workspace_entry.as_ref().is_some_and(|entry| {
            entry.workspace_id == holon_domain::agent_home_workspace_id(&agent.id)
        })
    }) {
        let mut details = Vec::new();
        if let Some(repo) = notice.last_known_repo.as_ref() {
            details.push(format!("repository: {}", repo.display()));
        }
        if let Some(branch) = notice.last_known_branch.as_deref() {
            details.push(format!("branch: {branch}"));
        }
        if let Some(commit) = notice.last_known_head_commit.as_deref() {
            details.push(format!("commit: {commit}"));
        }
        let last_known_line = if details.is_empty() {
            String::new()
        } else {
            format!("\nLast known worktree metadata: {}.", details.join(", "))
        };
        let reason_line = match notice.unavailable_reason.as_deref() {
            Some("directory_missing_lingering_git_record") => {
                " The directory is missing while its Git worktree record still exists; do not assume it was safely cleaned up."
            }
            _ => " Do not assume it was safely cleaned up.",
        };
        let recovery = turn_section(
            "workspace_recovery",
            format!(
                "The previous worktree root {:?} is missing (unavailable). Execution is now in your AgentHome.{reason_line}{last_known_line}\n\
                 Project commands targeting the unavailable root or implicit default directory are refused until you explicitly select or create a verified workspace.\n\
                 Verify that the task is still valid before acting on the input. \
                 Select a valid workspace (via `holon workspace switch` / `SwitchWorkspace` or `CreateWorktree` when exposed) before project operations, \
                 and ask the operator if the original branch is missing or conflicts rather than guessing a default branch.",
                notice.old_execution_root,
            ),
        );
        candidates.push(context_candidate(recovery.clone(), Some(recovery), true));
    }
    if let Some(event_turn) = crate::system_prompt::event_turn_section(current_message) {
        candidates.push(context_candidate(
            event_turn.clone(),
            Some(event_turn),
            true,
        ));
    }
    if let Some(constrained_repair) =
        crate::system_prompt::constrained_repair_section(current_message)
    {
        candidates.push(context_candidate(
            constrained_repair.clone(),
            Some(constrained_repair),
            true,
        ));
    }
    let execution_summary = execution_policy_summary_lines(execution).join("\n");
    candidates.push(context_candidate(
        section(
            "execution_environment",
            format!(
                "Execution environment summary (policy snapshot; host-local is not a strong sandbox guarantee):\n\
                 {}",
                execution_summary,
            ),
        ),
        None,
        false,
    ));
    let mut active_task_evidence = Vec::new();
    if active_task_count > 0 {
        let (rendered, evidence) = render_active_tasks_with_evidence(
            active_tasks,
            active_task_count,
            data.task_inspection_surface,
            data.command_preview,
        );
        active_task_evidence = evidence;
        candidates.push(context_candidate(
            turn_section("active_tasks", rendered),
            None,
            false,
        ));
    }

    if let Some(work_item) = current_work_item {
        candidates.push(context_candidate(
            turn_section(
                "current_work_item",
                render_current_work_item(
                    work_item,
                    &(data.current_work_scheduling)(work_item, active_wait_conditions),
                    plan_observations.plan(&work_item.id),
                    active_wait_conditions,
                ),
            ),
            Some(turn_section(
                "current_work_item",
                render_compact_current_work_item(work_item),
            )),
            true,
        ));
        if let Some(content) = render_current_work_refs(work_item, data.max_active_work_refs) {
            candidates.push(context_candidate(
                turn_section("current_work_refs", content),
                None,
                false,
            ));
        }
    } else {
        candidates.push(context_candidate(
            turn_section("current_work_item", render_empty_current_work_item()),
            None,
            false,
        ));
    }

    let recent_turn_window_start = recent_turn_window_start(turn_records.iter());
    let mut episode_evidence = Vec::new();
    if let Some((section, evidence)) = select_and_render_relevant_episode_memory_section(
        episodes,
        agent,
        current_work_item,
        current_message,
        config,
        config.prompt_budget_estimated_tokens,
        recent_turn_window_start,
    ) {
        episode_evidence = evidence;
        candidates.push(context_candidate(section, None, false));
    }

    let mut queued_work_item_evidence = Vec::new();
    if let Some((content, evidence)) = render_work_item_candidates_with_evidence(
        work_queue_projection,
        current_work_item.map(|item| item.id.as_str()),
        data.completion_report,
        plan_observations,
    ) {
        queued_work_item_evidence = evidence;
        candidates.push(context_candidate(
            turn_section("queued_blocked_work_items", content),
            None,
            false,
        ));
    }

    if let Some(worktree) = &agent.worktree_session {
        candidates.push(context_candidate(
            section(
                "worktree_session",
                format!(
                    "Managed worktree active:\n\
                     - Original working directory: {}\n\
                     - Original branch: {}\n\
                     - Worktree path: {}\n\
                     - Worktree branch: {}",
                    worktree.original_cwd.display(),
                    worktree.original_branch,
                    worktree.worktree_path.display(),
                    worktree.worktree_branch
                ),
            ),
            None,
            false,
        ));
    }

    if !skills.discoverable_skills.is_empty() {
        let rendered = render_skills_catalog_section(&skills.discoverable_skills);
        candidates.push(context_candidate(
            section("skills_catalog", rendered),
            None,
            false,
        ));
    }

    if !skills.active_skills.is_empty() {
        let rendered = skills
            .active_skills
            .iter()
            .map(|skill| {
                format!(
                    "- [{}][{}][{}] {} :: {}",
                    scope_label(&skill.scope),
                    activation_source_label(skill.activation_source),
                    activation_state_label(skill.activation_state),
                    skill.skill_id,
                    skill.path.display()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        candidates.push(context_candidate(
            turn_section(
                "active_skills",
                format!("Active skills (same-name precedence follows skills_catalog):\n{rendered}"),
            ),
            None,
            false,
        ));
    }

    if let Some(notes_content) = notes_content {
        candidates.push(context_candidate(
            section("agent_home_notes_catalog", notes_content.to_owned()),
            None,
            false,
        ));
    }

    candidates.push(context_candidate(
        section(
            "context_contract",
            "Interpret the memory block with this priority: current work item objective first, durable plan artifact second, todo_list third, and current work refs after that. This is an interpretation priority, not a guarantee about section ordering. Use prior briefs and recent tool results as continuity evidence across turns. When sources differ on task scope, treat the current work item's `objective` and plan artifact as the ground truth unless the current input explicitly changes it."
                .to_string(),
        ),
        None,
        false,
    ));

    let mut rendered_continuation_anchor: Option<RenderedContinuationAnchor<'_>> = None;
    let mut continuation_anchor_rendered = false;
    if let Some(source) = recovery_source {
        let root = &source.root_message;
        let root_projection = source
            .predecessors
            .iter()
            .filter(|attempt| attempt.source_message_id.as_deref() == Some(root.id.as_str()))
            .find_map(|attempt| attempt.input_projection.as_ref())
            .or_else(|| {
                source
                    .source_turns
                    .iter()
                    .filter_map(|turn| turn.idle_input_batch.as_ref())
                    .flat_map(|batch| &batch.items)
                    .find(|item| item.message_id == root.id)
            });
        let root_content = root_projection
            .map(|item| item.rendered.clone())
            .unwrap_or_else(|| {
                format!(
                    "{}\n{}",
                    message_header(root),
                    render_message_body_for_anchor(&root.body),
                )
            });
        let anchor = format!(
            "Provider recovery: continue the task of source turn {}, predecessor attempt {}. The current focus is not the recovery authority.\nRoot task input {} (original provenance):\n{}",
            source.source_turn().turn_id,
            source.predecessor_attempt_id,
            root.id,
            root_content,
        );
        continuation_anchor_rendered = true;
        candidates.push(context_candidate(
            turn_section("continuation_anchor", anchor.clone()),
            Some(turn_section("continuation_anchor", anchor)),
            true,
        ));
    } else if let Some(anchor) = render_continuation_anchor_with_decision(
        continuation_anchor_operator,
        current_message,
        continuation,
        current_work_item,
        config.prompt_budget_estimated_tokens,
        48,
    ) {
        continuation_anchor_rendered = true;
        candidates.push(context_candidate(
            turn_section("continuation_anchor", anchor.full.clone()),
            Some(turn_section("continuation_anchor", anchor.compact.clone())),
            true,
        ));
        rendered_continuation_anchor = Some(anchor);
    }

    let recent_turns_budget = config
        .prompt_budget_estimated_tokens
        .min(config.turn_projection_budget());
    let recent_turns_compact_budget = recent_turns_budget.min(128);
    if let Some(content) = render_captured_turns(
        observations,
        turn_records,
        messages,
        briefs,
        tools,
        transcript,
        current_message,
        current_work_item,
        recent_turns_budget,
    ) {
        // Reproject recent_turns lazily inside the planner against the actual
        // remaining budget when the full section does not fit.
        candidates.push(context_candidate(
            turn_section("recent_turns", content),
            None,
            false,
        ));
    }

    let continuation_present =
        if let Some(content) = continuation_context(current_message, continuation) {
            candidates.push(context_candidate(
                turn_section("continuation_context", content),
                None,
                false,
            ));
            true
        } else {
            false
        };

    let wake_hint_fallback = (!continuation_present)
        .then(|| render_wake_hint_context(current_message))
        .flatten();
    let mut pending_task_result_evidence = Vec::new();
    if let Some(rendered) = (data.render_pending_task_results)() {
        pending_task_result_evidence = rendered.evidence;
        let section = turn_section("pending_task_results", rendered.content);
        candidates.push(context_candidate(section.clone(), Some(section), true));
    }
    let batch = current_turn
        .and_then(|turn| turn.idle_input_batch.as_ref())
        .filter(|batch| batch.anchor_message_id == current_message.id);
    let (mut current_input_full, mut current_input_compact) = if let Some(batch) = batch {
        let mut visible = batch.clone();
        visible
            .items
            .retain(|item| seen_messages.insert(item.message_id.clone()));
        let section = turn_section("current_input", render_batch(&visible));
        // Already admitted evidence cannot be dropped to make room for new input.
        (section.clone(), section)
    } else if let Some(item) = data.current_input_projection {
        seen_messages.insert(current_message.id.clone());
        let section = turn_section(
            "current_input",
            format!("{}{}", BATCH_HEADER, item.rendered),
        );
        (section.clone(), section)
    } else {
        seen_messages.insert(current_message.id.clone());
        (
            render_current_input_section(
                current_message,
                config.prompt_budget_estimated_tokens,
                wake_hint_fallback.as_deref(),
            ),
            render_current_input_section(current_message, 48, wake_hint_fallback.as_deref()),
        )
    };
    if !input_admission {
        if let Some(notice) = data.current_input_notice {
            for section in [&mut current_input_full, &mut current_input_compact] {
                section.content = format!("{}\n\n{}", notice.render(), section.content);
            }
        }
        candidates.push(context_candidate(
            current_input_full,
            Some(current_input_compact),
            true,
        ));
    }
    if let Some(source) = recovery_source {
        let mut parts = Vec::new();
        for turn in source.source_turns {
            if let Some(content) =
                render_recovery_input_batches(data.operator_inputs, turn, &mut seen_messages)?
            {
                parts.push(content);
            }
        }
        if !parts.is_empty() {
            let section = turn_section("recovery_input_batches", parts.join("\n"));
            candidates.push(context_candidate(section.clone(), Some(section), true));
        }
    }
    if let Some(turn) = current_turn {
        if let Some(content) =
            render_live_input_batches(&turn.live_input_batches, &mut seen_messages)
        {
            let section = turn_section("current_live_input_batches", content);
            candidates.push(context_candidate(section.clone(), Some(section), true));
        }
        if turn.replay.is_some() {
            if let Some(content) =
                render_operator_inputs(data.operator_inputs, turn, &mut seen_messages)?
            {
                let section = turn_section("recovered_operator_inputs", content);
                candidates.push(context_candidate(section.clone(), Some(section), true));
            }
        }
    }

    let pinned_tokens = candidates
        .iter()
        .filter(|candidate| candidate.policy.pinned)
        .map(|candidate| {
            estimate_section_tokens(candidate.compact.as_ref().unwrap_or(&candidate.full))
        })
        .sum::<usize>();
    let admission_tokens = config
        .prompt_budget_estimated_tokens
        .saturating_sub(pinned_tokens);
    let recent_turns_section_overhead =
        estimate_section_tokens(&turn_section("recent_turns", String::new()));
    let render_recent_turns_for_budget = |target_section_budget: usize| -> Option<PromptSection> {
        let content_budget = target_section_budget.saturating_sub(recent_turns_section_overhead);
        let section = render_captured_turns(
            observations,
            turn_records,
            messages,
            briefs,
            tools,
            transcript,
            current_message,
            current_work_item,
            content_budget,
        )
        .map(|content| turn_section("recent_turns", content))?;
        let allocated = estimate_section_tokens(&section);
        if allocated <= target_section_budget {
            return Some(section);
        }
        // Account for any slight overshoot from inter-turn newline joining so
        // intermediate reprojection fits within the target section budget.
        let retry_budget = content_budget.saturating_sub(allocated - target_section_budget);
        render_captured_turns(
            observations,
            turn_records,
            messages,
            briefs,
            tools,
            transcript,
            current_message,
            current_work_item,
            retry_budget,
        )
        .map(|content| turn_section("recent_turns", content))
        .filter(|retried| estimate_section_tokens(retried) <= target_section_budget)
    };
    let plan = plan_context_with_budget_fallback(
        candidates,
        config.prompt_budget_estimated_tokens,
        |candidate_id, remaining_budget| {
            if candidate_id != "recent_turns" {
                return None;
            }
            if remaining_budget > recent_turns_compact_budget {
                if let Some(section) = render_recent_turns_for_budget(remaining_budget) {
                    return Some(ContextBudgetFallback::Truncated(section));
                }
            }
            Some(
                render_recent_turns_for_budget(recent_turns_compact_budget)
                    .map(ContextBudgetFallback::Compact)
                    .unwrap_or(ContextBudgetFallback::Omit),
            )
        },
    )?;
    if let Some((turn_section, later_non_turn)) =
        crate::first_stability_monotonicity_violation(&[], &plan.sections)
    {
        anyhow::bail!(
            "context stability monotonicity violated: non-TurnScoped section `{}` ({:?}) appeared after TurnScoped section `{}`",
            later_non_turn.id,
            later_non_turn.stability,
            turn_section.id
        );
    }
    let projection_evidence = build_projection_evidence(ProjectionEvidenceInputs {
        history: data.history,
        agent,
        current_message,
        current_work_item,
        max_active_work_refs: data.max_active_work_refs,
        plan: &plan,
        episode_evidence: &episode_evidence,
        queued_work_item_evidence: &queued_work_item_evidence,
        active_task_evidence: &active_task_evidence,
        pending_task_result_evidence: &pending_task_result_evidence,
        continuation_anchor_rendered,
        recovery_source,
        rendered_continuation_anchor: rendered_continuation_anchor.as_ref(),
    });
    let recent_turns_budget = if turn_records.is_empty() {
        None
    } else {
        plan.evidence
            .decisions
            .iter()
            .find(|decision| decision.candidate_id == "recent_turns")
            .and_then(|decision| match decision.outcome {
                ContextPlanOutcome::Full => Some(recent_turns_budget),
                ContextPlanOutcome::Compact => Some(recent_turns_compact_budget),
                ContextPlanOutcome::Truncated => Some(decision.allocated_estimated_tokens),
                _ => None,
            })
    };
    Ok(ContextAssembly {
        plan,
        projection_evidence,
        recent_turns_budget,
        admission_tokens,
    })
}

/// Render already prepared history at the caller's selected budget.
pub fn reproject_recent_turns(
    history: CapturedHistory<'_>,
    current_message: &MessageEnvelope,
    current_work_item: Option<&WorkItemRecord>,
    budget: usize,
) -> Option<PromptSection> {
    render_captured_turns(
        history.observations,
        history.turn_records,
        history.messages,
        history.briefs,
        history.tools,
        history.transcript,
        current_message,
        current_work_item,
        budget,
    )
    .map(|content| turn_section("recent_turns", content))
}

fn context_candidate(
    full: PromptSection,
    compact: Option<PromptSection>,
    pinned: bool,
) -> ContextCandidate {
    let policy = context_candidate_policy(&full.id, pinned);
    ContextCandidate::new(full, compact, policy)
}

pub(crate) const KNOWN_CONTEXT_CANDIDATE_POLICIES: &[(&str, RetentionPriority, DropTier, u16)] = &[
    // AgentScoped prefix (10..=40): stable across turns for cache reuse.
    ("agent", RetentionPriority::High, DropTier::Last, 10),
    (
        "execution_environment",
        RetentionPriority::High,
        DropTier::Last,
        20,
    ),
    (
        "worktree_session",
        RetentionPriority::Normal,
        DropTier::Late,
        25,
    ),
    (
        "skills_catalog",
        RetentionPriority::Low,
        DropTier::Early,
        30,
    ),
    (
        "agent_home_notes_catalog",
        RetentionPriority::Low,
        DropTier::Early,
        35,
    ),
    (
        "context_contract",
        RetentionPriority::High,
        DropTier::Last,
        40,
    ),
    // TurnScoped suffix (45..=195): per-turn directives, work state, and inputs.
    (
        "workspace_recovery",
        RetentionPriority::Critical,
        DropTier::Last,
        45,
    ),
    (
        "event_turn",
        RetentionPriority::Critical,
        DropTier::Last,
        46,
    ),
    (
        "constrained_repair",
        RetentionPriority::Critical,
        DropTier::Last,
        47,
    ),
    ("active_tasks", RetentionPriority::High, DropTier::Late, 48),
    (
        "current_work_item",
        RetentionPriority::Critical,
        DropTier::Last,
        50,
    ),
    (
        "current_work_refs",
        RetentionPriority::High,
        DropTier::Late,
        60,
    ),
    (
        "relevant_episode_memory",
        RetentionPriority::Normal,
        DropTier::Normal,
        70,
    ),
    (
        "queued_blocked_work_items",
        RetentionPriority::Normal,
        DropTier::Normal,
        90,
    ),
    (
        "active_skills",
        RetentionPriority::Normal,
        DropTier::Normal,
        130,
    ),
    (
        "continuation_anchor",
        RetentionPriority::Critical,
        DropTier::Last,
        160,
    ),
    ("recent_turns", RetentionPriority::High, DropTier::Late, 170),
    (
        "continuation_context",
        RetentionPriority::High,
        DropTier::Last,
        180,
    ),
    (
        "pending_task_results",
        RetentionPriority::Critical,
        DropTier::Last,
        185,
    ),
    (
        "current_input",
        RetentionPriority::Critical,
        DropTier::Last,
        190,
    ),
    (
        "recovery_input_batches",
        RetentionPriority::Critical,
        DropTier::Last,
        192,
    ),
    (
        "recovered_operator_inputs",
        RetentionPriority::Critical,
        DropTier::Last,
        194,
    ),
    (
        "current_live_input_batches",
        RetentionPriority::Critical,
        DropTier::Last,
        195,
    ),
];

fn context_candidate_policy(id: &str, pinned: bool) -> ContextCandidatePolicy {
    let (priority, drop_tier, render_order) = KNOWN_CONTEXT_CANDIDATE_POLICIES
        .iter()
        .find_map(|&(known_id, priority, drop_tier, render_order)| {
            (known_id == id).then_some((priority, drop_tier, render_order))
        })
        .unwrap_or((RetentionPriority::Normal, DropTier::Normal, u16::MAX));
    ContextCandidatePolicy {
        pinned,
        priority,
        drop_tier,
        render_order,
    }
}

struct ProjectionEvidenceInputs<'a> {
    history: CapturedHistory<'a>,
    agent: &'a AgentState,
    current_message: &'a MessageEnvelope,
    current_work_item: Option<&'a WorkItemRecord>,
    max_active_work_refs: usize,
    plan: &'a ContextPlan,
    episode_evidence: &'a [RenderedEpisodeBlockEvidence],
    queued_work_item_evidence: &'a [RenderedWorkItemCandidateEvidence],
    active_task_evidence: &'a [RenderedActiveTaskEvidence],
    pending_task_result_evidence: &'a [PendingTaskResultEvidence],
    continuation_anchor_rendered: bool,
    recovery_source: Option<RecoveryContext<'a>>,
    rendered_continuation_anchor: Option<&'a RenderedContinuationAnchor<'a>>,
}

fn planned_section_byte_limit(plan: &ContextPlan, section_id: &str) -> Option<usize> {
    let decision = plan
        .evidence
        .decisions
        .iter()
        .find(|decision| decision.candidate_id == section_id)?;
    if decision.outcome != ContextPlanOutcome::Truncated {
        return None;
    }
    plan.sections
        .iter()
        .find(|section| section.id == section_id)
        .map(|section| section.content.len())
}

fn section_was_selected(plan: &ContextPlan, section_id: &str) -> bool {
    plan.evidence.decisions.iter().any(|decision| {
        decision.candidate_id == section_id && decision.outcome != ContextPlanOutcome::Omitted
    })
}

fn build_projection_evidence(inputs: ProjectionEvidenceInputs<'_>) -> ProjectionEvidenceIndex {
    let ProjectionEvidenceInputs {
        history,
        agent,
        current_message,
        current_work_item,
        max_active_work_refs,
        plan,
        episode_evidence,
        queued_work_item_evidence,
        active_task_evidence,
        pending_task_result_evidence,
        continuation_anchor_rendered,
        recovery_source,
        rendered_continuation_anchor,
    } = inputs;
    let CapturedHistory {
        observations,
        turn_records,
        messages,
        briefs,
        tools,
        ..
    } = history;
    let mut evidence = ProjectionEvidenceIndex::new();
    let current_owner = effective_activation_owner(agent, current_message.work_item_id.as_deref());
    evidence.insert(
        "current_input".into(),
        vec![ProjectionEvidenceRef::new(
            format!("message:{}", current_message.id),
            ProjectionEvidenceRole::CurrentInput,
            current_owner.clone(),
        )],
    );
    if let Some(work_item) = current_work_item {
        let owner = projection_owner(Some(&work_item.id), &agent.id);
        let work_item_ref = ProjectionEvidenceRef::new(
            format!("work_item:{}", work_item.id),
            ProjectionEvidenceRole::WorkItemState,
            owner.clone(),
        );
        evidence.insert("current_work_item".into(), vec![work_item_ref]);
        let work_refs = work_item
            .work_refs
            .iter()
            .filter(|work_ref| work_ref.status == WorkItemRefStatus::Active)
            .take(max_active_work_refs)
            .map(|work_ref| {
                ProjectionEvidenceRef::new(
                    work_ref.ref_id.clone(),
                    ProjectionEvidenceRole::Supporting,
                    owner.clone(),
                )
            })
            .collect::<Vec<_>>();
        if !work_refs.is_empty() {
            evidence.insert("current_work_refs".into(), work_refs);
        }
    }

    if !episode_evidence.is_empty() {
        let limit = planned_section_byte_limit(plan, "relevant_episode_memory");
        let mut episode_refs = Vec::new();
        for block in episode_evidence {
            if limit.is_some_and(|max_bytes| block.start_byte >= max_bytes) {
                continue;
            }
            let owner = projection_owner(block.work_item_id.as_deref(), &agent.id);
            episode_refs.push(ProjectionEvidenceRef::new(
                format!("episode:{}", block.episode_id),
                ProjectionEvidenceRole::Supporting,
                owner.clone(),
            ));
            if let (Some(work_item_id), Some(ref_byte)) = (
                block.work_item_id.as_deref(),
                block.work_item_ref_start_byte,
            ) {
                if limit.is_none_or(|max_bytes| ref_byte < max_bytes) {
                    episode_refs.push(ProjectionEvidenceRef::new(
                        format!("work_item:{work_item_id}"),
                        ProjectionEvidenceRole::Reference,
                        owner.clone(),
                    ));
                }
            }
            for nested_ref in &block.nested_refs {
                if limit.is_some_and(|max_bytes| nested_ref.start_byte >= max_bytes) {
                    continue;
                }
                episode_refs.push(ProjectionEvidenceRef::new(
                    nested_ref.reference.clone(),
                    ProjectionEvidenceRole::Supporting,
                    owner.clone(),
                ));
            }
        }
        sort_section_evidence(&mut episode_refs);
        if !episode_refs.is_empty() {
            evidence.insert("relevant_episode_memory".into(), episode_refs);
        }
    }

    if !queued_work_item_evidence.is_empty() {
        let limit = planned_section_byte_limit(plan, "queued_blocked_work_items");
        let mut queued_refs = Vec::new();
        for item in queued_work_item_evidence {
            if limit.is_some_and(|max_bytes| item.start_byte >= max_bytes) {
                continue;
            }
            let owner = projection_owner(Some(&item.work_item_id), &agent.id);
            queued_refs.push(ProjectionEvidenceRef::new(
                format!("work_item:{}", item.work_item_id),
                ProjectionEvidenceRole::WorkItemState,
                owner.clone(),
            ));
            if let (Some(brief_id), Some(brief_byte)) = (
                item.completion_brief_id.as_deref(),
                item.completion_brief_start_byte,
            ) {
                if limit.is_none_or(|max_bytes| brief_byte < max_bytes) {
                    queued_refs.push(ProjectionEvidenceRef::new(
                        format!("brief:{brief_id}"),
                        ProjectionEvidenceRole::Result,
                        owner,
                    ));
                }
            }
        }
        sort_section_evidence(&mut queued_refs);
        if !queued_refs.is_empty() {
            evidence.insert("queued_blocked_work_items".into(), queued_refs);
        }
    }

    if !active_task_evidence.is_empty() {
        let limit = planned_section_byte_limit(plan, "active_tasks");
        let mut active_task_refs = Vec::new();
        for task in active_task_evidence {
            if limit.is_some_and(|max_bytes| task.start_byte >= max_bytes) {
                continue;
            }
            let owner = projection_owner(task.work_item_id.as_deref(), &agent.id);
            active_task_refs.push(ProjectionEvidenceRef::new(
                format!("task:{}", task.task_id),
                ProjectionEvidenceRole::Lifecycle,
                owner.clone(),
            ));
            if let (Some(work_item_id), Some(ref_byte)) =
                (task.work_item_id.as_deref(), task.work_item_ref_start_byte)
            {
                if limit.is_none_or(|max_bytes| ref_byte < max_bytes) {
                    active_task_refs.push(ProjectionEvidenceRef::new(
                        format!("work_item:{work_item_id}"),
                        ProjectionEvidenceRole::Reference,
                        owner,
                    ));
                }
            }
        }
        sort_section_evidence(&mut active_task_refs);
        if !active_task_refs.is_empty() {
            evidence.insert("active_tasks".into(), active_task_refs);
        }
    }

    if !pending_task_result_evidence.is_empty() {
        let limit = planned_section_byte_limit(plan, "pending_task_results");
        let mut pending_refs = Vec::new();
        for entry in pending_task_result_evidence {
            if limit.is_some_and(|max_bytes| entry.start_byte >= max_bytes) {
                continue;
            }
            let owner = entry
                .work_item_id
                .as_deref()
                .map(|work_item_id| ProjectionOwner::WorkItem {
                    work_item_id: work_item_id.to_owned(),
                })
                .unwrap_or_else(|| ProjectionOwner::AgentLifecycle {
                    agent_id: agent.id.clone(),
                });
            let task_ref = if !entry.task_id.is_empty() {
                format!("task:{}", entry.task_id)
            } else {
                format!("task_result:{}", entry.result_identity)
            };
            pending_refs.push(ProjectionEvidenceRef::new(
                task_ref,
                ProjectionEvidenceRole::Result,
                owner.clone(),
            ));
            if let (Some(work_item_id), Some(ref_byte)) = (
                entry.work_item_id.as_deref(),
                entry.work_item_ref_start_byte,
            ) {
                if limit.is_none_or(|max_bytes| ref_byte < max_bytes) {
                    pending_refs.push(ProjectionEvidenceRef::new(
                        format!("work_item:{work_item_id}"),
                        ProjectionEvidenceRole::Reference,
                        owner.clone(),
                    ));
                }
            }
            if let Some(source_id) = entry.rendered_source_message_id.as_deref() {
                if entry
                    .source_start_byte
                    .is_none_or(|byte| limit.is_none_or(|max_bytes| byte < max_bytes))
                {
                    pending_refs.push(ProjectionEvidenceRef::new(
                        format!("message:{source_id}"),
                        ProjectionEvidenceRole::Input,
                        owner.clone(),
                    ));
                }
            }
            if let Some(reply_id) = entry.rendered_reply_message_id.as_deref() {
                if entry
                    .reply_start_byte
                    .is_none_or(|byte| limit.is_none_or(|max_bytes| byte < max_bytes))
                {
                    pending_refs.push(ProjectionEvidenceRef::new(
                        format!("message:{reply_id}"),
                        ProjectionEvidenceRole::Result,
                        owner.clone(),
                    ));
                }
            } else if let Some(reply_ref_id) = entry.rendered_reply_ref_message_id.as_deref() {
                if entry
                    .reply_ref_start_byte
                    .is_none_or(|byte| limit.is_none_or(|max_bytes| byte < max_bytes))
                {
                    pending_refs.push(ProjectionEvidenceRef::new(
                        format!("message:{reply_ref_id}"),
                        ProjectionEvidenceRole::Reference,
                        owner,
                    ));
                }
            }
        }
        sort_section_evidence(&mut pending_refs);
        if !pending_refs.is_empty() {
            evidence.insert("pending_task_results".into(), pending_refs);
        }
    }

    if continuation_anchor_rendered {
        let recent_turns_selected = section_was_selected(plan, "recent_turns");
        let history_message_ids: BTreeSet<&str> =
            messages.iter().map(|message| message.id.as_str()).collect();
        let anchor_owner = |message: &MessageEnvelope| {
            message
                .work_item_id
                .as_deref()
                .map(|work_item_id| ProjectionOwner::WorkItem {
                    work_item_id: work_item_id.to_owned(),
                })
                .unwrap_or_else(|| current_owner.clone())
        };
        let mut anchor_refs = Vec::new();
        if let Some(source) = recovery_source {
            let root = &source.root_message;
            if root.id != current_message.id {
                anchor_refs.push(ProjectionEvidenceRef::new(
                    format!("message:{}", root.id),
                    ProjectionEvidenceRole::Supporting,
                    anchor_owner(root),
                ));
            }
        } else if let Some(anchor) = rendered_continuation_anchor {
            if let Some(operator) = anchor.anchored_operator {
                // Full body projection always records canonical evidence so
                // `canonical_evidence_unique` flags cross-section duplication.
                // Lightweight `message_seq` pointers record evidence whenever
                // `recent_turns` is omitted or does not carry `operator`.
                if anchor.embeds_full_body
                    || !recent_turns_selected
                    || !history_message_ids.contains(operator.id.as_str())
                {
                    anchor_refs.push(ProjectionEvidenceRef::new(
                        format!("message:{}", operator.id),
                        ProjectionEvidenceRole::Supporting,
                        anchor_owner(operator),
                    ));
                }
            }
        }
        anchor_refs.sort();
        if !anchor_refs.is_empty() {
            evidence.insert("continuation_anchor".into(), anchor_refs);
        }
    }

    // `recent_turns` deliberately records each historical record's actual owner
    // (rather than inheriting `current_owner`) so legacy cross-owner leakage in
    // Phase 0/1 observations stays visible to `evidence_owner_consistent`.
    let turn_owners = turn_records
        .iter()
        .map(|turn| (turn.turn_id.as_str(), turn.effective_owner()))
        .collect::<BTreeMap<_, _>>();
    let mut recent_turn_refs = turn_records
        .iter()
        .map(|turn| {
            ProjectionEvidenceRef::new(
                format!("turn:{}", turn.turn_id),
                ProjectionEvidenceRole::Turn,
                ProjectionOwner::from(&turn.effective_owner()),
            )
        })
        .collect::<Vec<_>>();
    let direct_predecessor_id = messages
        .iter()
        .max_by(|left, right| compare_message_recency(left, right))
        .map(|message| message.id.as_str());
    for message in messages.iter() {
        let owner = observations
            .assigned_turn_for_message(&message.id)
            .and_then(|turn_id| turn_owners.get(turn_id))
            .map(ProjectionOwner::from)
            .unwrap_or_else(|| projection_owner(message.work_item_id.as_deref(), &agent.id));
        recent_turn_refs.push(ProjectionEvidenceRef::new(
            format!("message:{}", message.id),
            if direct_predecessor_id == Some(message.id.as_str()) {
                ProjectionEvidenceRole::DirectPredecessor
            } else {
                ProjectionEvidenceRole::Input
            },
            owner,
        ));
    }
    for brief in briefs.iter() {
        let owner = brief
            .turn_id
            .as_deref()
            .and_then(|turn_id| turn_owners.get(turn_id))
            .map(ProjectionOwner::from)
            .unwrap_or_else(|| projection_owner(brief.work_item_id.as_deref(), &agent.id));
        recent_turn_refs.push(ProjectionEvidenceRef::new(
            format!("brief:{}", brief.id),
            ProjectionEvidenceRole::Result,
            owner,
        ));
    }
    for tool in tools.iter() {
        let owner = tool
            .turn_id
            .as_deref()
            .and_then(|turn_id| turn_owners.get(turn_id))
            .map(ProjectionOwner::from)
            .unwrap_or_else(|| projection_owner(tool.work_item_id.as_deref(), &agent.id));
        recent_turn_refs.push(ProjectionEvidenceRef::new(
            format!("tool_execution:{}", tool.id),
            ProjectionEvidenceRole::ToolResult,
            owner,
        ));
    }
    recent_turn_refs.sort();
    if !recent_turn_refs.is_empty() {
        evidence.insert("recent_turns".into(), recent_turn_refs);
    }
    evidence
}

/// Build recent-turn evidence for scoped history selectors where records
/// without a resolved turn owner inherit the caller's explicit `fallback_owner`.
pub fn build_recent_turn_projection_evidence(
    history: CapturedHistory<'_>,
    fallback_owner: ProjectionOwner,
) -> Vec<ProjectionEvidenceRef> {
    let CapturedHistory {
        observations,
        turn_records,
        messages,
        briefs,
        tools,
        ..
    } = history;
    // `recent_turns` deliberately records each historical record's actual owner
    // (rather than inheriting `current_owner`) so legacy cross-owner leakage in
    // Phase 0/1 observations stays visible to `evidence_owner_consistent`.
    let turn_owners = turn_records
        .iter()
        .map(|turn| (turn.turn_id.as_str(), turn.effective_owner()))
        .collect::<BTreeMap<_, _>>();
    let owner_for_turn = |turn_id: Option<&str>| {
        turn_id
            .and_then(|turn_id| turn_owners.get(turn_id))
            .map(ProjectionOwner::from)
            .unwrap_or_else(|| fallback_owner.clone())
    };
    let mut evidence = turn_records
        .iter()
        .map(|turn| {
            ProjectionEvidenceRef::new(
                format!("turn:{}", turn.turn_id),
                ProjectionEvidenceRole::Turn,
                ProjectionOwner::from(&turn.effective_owner()),
            )
        })
        .collect::<Vec<_>>();
    let direct_predecessor_id = messages
        .iter()
        .max_by(|left, right| compare_message_recency(left, right))
        .map(|message| message.id.as_str());
    evidence.extend(messages.iter().map(|message| {
        ProjectionEvidenceRef::new(
            format!("message:{}", message.id),
            if direct_predecessor_id == Some(message.id.as_str()) {
                ProjectionEvidenceRole::DirectPredecessor
            } else {
                ProjectionEvidenceRole::Input
            },
            owner_for_turn(observations.assigned_turn_for_message(&message.id)),
        )
    }));
    evidence.extend(briefs.iter().map(|brief| {
        ProjectionEvidenceRef::new(
            format!("brief:{}", brief.id),
            ProjectionEvidenceRole::Result,
            owner_for_turn(brief.turn_id.as_deref()),
        )
    }));
    evidence.extend(tools.iter().map(|tool| {
        ProjectionEvidenceRef::new(
            format!("tool_execution:{}", tool.id),
            ProjectionEvidenceRole::ToolResult,
            owner_for_turn(tool.turn_id.as_deref()),
        )
    }));
    evidence.sort();
    evidence.dedup();
    evidence
}

/// Derive the effective activation owner from `current_execution_binding`
/// (`owner`, then legacy `work_item_id`), falling back to an optional
/// `fallback_work_item_id` or `LegacyUnbound`.
pub(crate) fn effective_activation_owner(
    agent: &AgentState,
    fallback_work_item_id: Option<&str>,
) -> ProjectionOwner {
    agent
        .current_execution_binding
        .as_ref()
        .and_then(|binding| binding.owner.as_ref())
        .map(ProjectionOwner::from)
        .or_else(|| {
            agent
                .current_execution_binding
                .as_ref()
                .and_then(|binding| binding.work_item_id.as_ref())
                .map(|work_item_id| ProjectionOwner::WorkItem {
                    work_item_id: work_item_id.clone(),
                })
        })
        .unwrap_or_else(|| projection_owner(fallback_work_item_id, &agent.id))
}

fn sort_section_evidence(refs: &mut Vec<ProjectionEvidenceRef>) {
    refs.sort();
    // Deduplicate only lightweight cross-reference pointers within a section
    // (for example multiple tasks pointing to the same `work_item:*` or shared
    // `reply_source_ref`); keep canonical roles un-deduplicated so intra-section
    // duplicate projections still surface in `canonical_evidence_unique`.
    let mut seen_references = BTreeSet::new();
    refs.retain(|item| {
        if item.role == ProjectionEvidenceRole::Reference {
            seen_references.insert((item.reference.clone(), item.owner.clone()))
        } else {
            true
        }
    });
}

fn projection_owner(work_item_id: Option<&str>, agent_id: &str) -> ProjectionOwner {
    work_item_id
        .map(|work_item_id| ProjectionOwner::WorkItem {
            work_item_id: work_item_id.to_string(),
        })
        .unwrap_or_else(|| ProjectionOwner::LegacyUnbound {
            agent_id: agent_id.to_string(),
        })
}

fn render_recovery_input_batches(
    operator_inputs: &OperatorInputLookup<'_>,
    turn: &TurnRecord,
    seen_messages: &mut BTreeSet<String>,
) -> Result<Option<String>> {
    let mut parts = Vec::new();
    if let Some(batch) = turn.idle_input_batch.as_ref() {
        let mut visible = batch.clone();
        visible
            .items
            .retain(|item| seen_messages.insert(item.message_id.clone()));
        if !visible.items.is_empty() {
            parts.push(render_batch(&visible));
        }
    }
    if let Some(content) = render_live_input_batches(&turn.live_input_batches, seen_messages) {
        parts.push(content);
    }
    if let Some(content) = render_operator_inputs(operator_inputs, turn, seen_messages)? {
        parts.push(content);
    }
    Ok((!parts.is_empty()).then(|| {
        format!(
            "Provider recovery evidence from source turn {} (original provenance):\n{}",
            turn.turn_id,
            parts.join("\n")
        )
    }))
}

fn render_operator_inputs(
    operator_inputs: &OperatorInputLookup<'_>,
    turn: &TurnRecord,
    seen_messages: &mut BTreeSet<String>,
) -> Result<Option<String>> {
    let parts = operator_inputs(&turn.turn_id)
        .iter()
        .filter(|input| seen_messages.insert(input.id.clone()))
        .map(|message| {
            let mut provenance = serde_json::to_value(message)?;
            provenance.as_object_mut().expect("message envelope is an object").remove("body");
            Ok(format!(
                "Recovered operator interjection (original admission and provenance):\nsource_ref: message:{}\nprovenance: {}\nbody:\n{}\n",
                message.id,
                serde_json::to_string(&provenance)?,
                message_body_text(&message.body),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
}

fn render_live_input_batches(
    batches: &[LiveInputBatchRecord],
    seen_messages: &mut BTreeSet<String>,
) -> Option<String> {
    let mut seen_batches = BTreeSet::new();
    let mut text = String::new();
    for batch in batches {
        if !seen_batches.insert(&batch.safe_point) {
            continue;
        }
        let items: Vec<_> = batch
            .items
            .iter()
            .filter(|item| seen_messages.insert(item.message_id.clone()))
            .cloned()
            .collect();
        if items.is_empty() {
            continue;
        }
        let mut visible = batch.clone();
        visible.items = items;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&visible.rendered_text());
    }
    (!text.is_empty()).then_some(text)
}

pub const SKILLS_CATALOG_DESCRIPTION_MAX_CHARS: usize = 160;
pub const SKILLS_CATALOG_MAX_CHARS: usize = 4_800;

const SKILLS_CATALOG_HEADER: &str = "Discovered skills catalog (same-name precedence: workspace > agent > user; lower-precedence duplicates are omitted):";

fn compact_skill_description(description: &str, max_chars: usize) -> String {
    let mut collapsed = String::new();
    for word in description.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut truncated = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

pub(crate) fn render_skills_catalog_section(skills: &[holon_domain::SkillCatalogEntry]) -> String {
    let compact_lines: Vec<String> = skills
        .iter()
        .map(|skill| {
            format!(
                "- [{}] {} :: {}",
                scope_label(&skill.scope),
                skill.name,
                skill.path.display()
            )
        })
        .collect();
    let full_lines: Vec<String> = skills
        .iter()
        .zip(&compact_lines)
        .map(|(skill, compact)| {
            let description =
                compact_skill_description(&skill.description, SKILLS_CATALOG_DESCRIPTION_MAX_CHARS);
            if description.is_empty() {
                compact.clone()
            } else {
                format!("{compact} ({description})")
            }
        })
        .collect();

    // Reserve space for every skill's compact index line first so path
    // discoverability is never dropped while keeping total length <= cap.
    let base_chars = SKILLS_CATALOG_HEADER.chars().count()
        + compact_lines
            .iter()
            .map(|line| 1 + line.chars().count())
            .sum::<usize>();
    let mut extra_budget = SKILLS_CATALOG_MAX_CHARS.saturating_sub(base_chars);
    let mut overflowed = false;

    let mut lines = Vec::with_capacity(1 + skills.len());
    lines.push(SKILLS_CATALOG_HEADER.to_string());
    for (compact, full) in compact_lines.into_iter().zip(full_lines) {
        let extra_chars = full.chars().count().saturating_sub(compact.chars().count());
        if !overflowed && extra_chars <= extra_budget {
            extra_budget -= extra_chars;
            lines.push(full);
        } else {
            overflowed = true;
            lines.push(compact);
        }
    }
    lines.join("\n")
}

fn scope_label(scope: &holon_domain::SkillScope) -> &'static str {
    match scope {
        holon_domain::SkillScope::UserGlobal => "user_global",
        holon_domain::SkillScope::Agent => "agent",
        holon_domain::SkillScope::Workspace => "workspace",
    }
}

fn activation_source_label(source: holon_domain::SkillActivationSource) -> &'static str {
    match source {
        holon_domain::SkillActivationSource::Explicit => "explicit",
        holon_domain::SkillActivationSource::ImplicitFromCatalog => "implicit_from_catalog",
        holon_domain::SkillActivationSource::Restored => "restored",
        holon_domain::SkillActivationSource::Inherited => "inherited",
    }
}

fn activation_state_label(state: holon_domain::SkillActivationState) -> &'static str {
    match state {
        holon_domain::SkillActivationState::TurnActive => "turn_active",
        holon_domain::SkillActivationState::SessionActive => "session_active",
    }
}

#[cfg(test)]
mod tests;
