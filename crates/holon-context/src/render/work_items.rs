//! Prompt views over captured WorkItems, plans, and scheduling projections.
use std::collections::BTreeMap;

use holon_domain::{
    work_item_scheduling::{WorkItemCandidateClass, WorkItemSchedulingProjection},
    TodoItemState, WaitConditionRecord, WorkItemPlanArtifact, WorkItemRecord, WorkItemRefStatus,
};
use holon_system::utf8::truncate_text;

use super::bounded_inline;

pub trait PlanArtifactLookup {
    fn plan(&self, id: &str) -> Option<&WorkItemPlanArtifact>;
}

impl PlanArtifactLookup for BTreeMap<String, WorkItemPlanArtifact> {
    fn plan(&self, id: &str) -> Option<&WorkItemPlanArtifact> {
        self.get(id)
    }
}

/// Prompt display-window bounds for `ContextWorkQueue`.
/// Kept generous enough for open/waiting categories so active WorkItems remain
/// visible across unfocused `system_tick` wakes without bloating the prompt.
pub const CONTEXT_TRIGGERED_BLOCKED_LIMIT: usize = 5;
pub const CONTEXT_QUEUED_RUNNABLE_LIMIT: usize = 5;
pub const CONTEXT_YIELDED_LIMIT: usize = 5;
pub const CONTEXT_WAITING_FOR_OPERATOR_LIMIT: usize = 6;
pub const CONTEXT_WAITING_ON_TASKS_LIMIT: usize = 6;
pub const CONTEXT_BLOCKED_LIMIT: usize = 6;
pub const CONTEXT_COMPLETING_LIMIT: usize = 3;
pub const CONTEXT_COMPLETED_RECENT_LIMIT: usize = 3;

/// Context owns only its existing display windows, not a second queue inventory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ContextWorkQueue {
    pub current: Option<WorkItemRecord>,
    pub current_runnable: Option<WorkItemSchedulingProjection>,
    pub triggered_blocked: Vec<WorkItemSchedulingProjection>,
    pub queued_runnable: Vec<WorkItemSchedulingProjection>,
    pub yielded: Vec<WorkItemSchedulingProjection>,
    pub waiting_for_operator: Vec<WorkItemSchedulingProjection>,
    pub waiting_on_tasks: Vec<WorkItemSchedulingProjection>,
    pub blocked: Vec<WorkItemSchedulingProjection>,
    pub completing: Vec<WorkItemSchedulingProjection>,
    pub completed_recent: Vec<WorkItemSchedulingProjection>,
}

pub const COMPLETION_SUMMARY_CHAR_LIMIT: usize = 160;

#[derive(Clone, Copy)]
pub struct CompletionReport<'a> {
    pub text: &'a str,
    pub brief_id: Option<&'a str>,
}

pub fn render_current_work_item(
    work_item: &WorkItemRecord,
    scheduling: &WorkItemSchedulingProjection,
    plan_artifact: Option<&WorkItemPlanArtifact>,
    active_wait_conditions: &[WaitConditionRecord],
) -> String {
    let mut lines = vec![
        "Current work item:".to_string(),
        format!("- Id: {}", work_item.id),
        format!("- State: {:?}", work_item.state),
        format!("- Scheduling state: {:?}", scheduling.scheduling_state),
        format!("- Readiness: {:?}", scheduling.readiness),
        format!("- Reason: {:?}", scheduling.reason_code),
        format!("- Objective: {}", work_item.objective),
        format!(
            "- Plan status: {}",
            work_item_plan_status_label(work_item.plan_status)
        ),
    ];
    lines.extend(render_work_item_plan_artifact_lines(plan_artifact, "- "));
    if !work_item.todo_list.is_empty() {
        lines.push("- Todo list:".to_string());
        lines.extend(work_item.todo_list.iter().map(|item| {
            let state = match item.state {
                TodoItemState::Pending => "pending",
                TodoItemState::InProgress => "in_progress",
                TodoItemState::Completed => "completed",
            };
            format!("  - [{state}] {}", item.text)
        }));
    }
    if let Some(blocked_by) = work_item.blocked_by.as_deref() {
        lines.push(format!("- Blocked by: {blocked_by}"));
    }
    let waits = active_wait_conditions
        .iter()
        .filter(|condition| condition.work_item_id.as_deref() == Some(work_item.id.as_str()))
        .collect::<Vec<_>>();
    if !waits.is_empty() {
        lines.push("- Active waits:".to_string());
        lines.extend(waits.into_iter().take(4).map(|condition| {
            let subject = condition
                .subject_ref
                .as_deref()
                .map(|subject| format!(" :: subject_ref={subject}"))
                .unwrap_or_default();
            format!("  - {}{subject}", condition.waiting_for)
        }));
    }
    lines.join("\n")
}

pub fn render_compact_current_work_item(work_item: &WorkItemRecord) -> String {
    format!(
        "Current work item:\n- Id: {}\n- Objective: {}",
        work_item.id,
        bounded_inline(&work_item.objective, 96)
    )
}

pub fn render_empty_current_work_item() -> String {
    "Current work item: none.\nNo focused WorkItem is attached to this turn.".to_string()
}

pub fn render_current_work_refs(
    work_item: &WorkItemRecord,
    max_active_refs: usize,
) -> Option<String> {
    let refs = work_item
        .work_refs
        .iter()
        .filter(|work_ref| work_ref.status == WorkItemRefStatus::Active)
        .take(max_active_refs)
        .collect::<Vec<_>>();
    if refs.is_empty() {
        return None;
    }
    let mut lines = vec!["Current WorkItem refs. Reopen only when needed:".to_string()];
    for work_ref in refs {
        let title = work_ref
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(&work_ref.ref_id);
        let source = work_ref
            .source_ref
            .as_deref()
            .map(|source_ref| format!(" :: source_ref={source_ref}"))
            .unwrap_or_default();
        lines.push(format!(
            "- [{}] {} :: ref={} :: reason={}{}",
            work_ref_kind_label(work_ref.kind),
            truncate_text(title, 120),
            work_ref.ref_id,
            truncate_text(&work_ref.reason, 140),
            source
        ));
    }
    Some(lines.join("\n"))
}

fn work_ref_kind_label(kind: holon_domain::WorkItemRefKind) -> &'static str {
    match kind {
        holon_domain::WorkItemRefKind::File => "file",
        holon_domain::WorkItemRefKind::ToolExecution => "tool_execution",
        holon_domain::WorkItemRefKind::Issue => "issue",
        holon_domain::WorkItemRefKind::Pr => "pr",
        holon_domain::WorkItemRefKind::Url => "url",
        holon_domain::WorkItemRefKind::Memory => "memory",
        holon_domain::WorkItemRefKind::Task => "task",
        holon_domain::WorkItemRefKind::Wait => "wait",
        holon_domain::WorkItemRefKind::Workspace => "workspace",
        holon_domain::WorkItemRefKind::Other => "other",
    }
}

fn work_item_plan_status_label(status: holon_domain::WorkItemPlanStatus) -> &'static str {
    match status {
        holon_domain::WorkItemPlanStatus::Draft => "draft",
        holon_domain::WorkItemPlanStatus::Ready => "ready",
        holon_domain::WorkItemPlanStatus::NeedsInput => "needs_input",
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedWorkItemCandidateEvidence {
    pub start_byte: usize,
    pub work_item_id: String,
    pub completion_brief_id: Option<String>,
    pub completion_brief_start_byte: Option<usize>,
}

pub fn render_work_item_candidates<'a>(
    projection: &'a ContextWorkQueue,
    displayed_work_item_id: Option<&str>,
    completion_reports: impl Fn(&'a WorkItemRecord) -> Option<CompletionReport<'a>>,
    plan_observations: &dyn PlanArtifactLookup,
) -> Option<String> {
    render_work_item_candidates_with_evidence(
        projection,
        displayed_work_item_id,
        completion_reports,
        plan_observations,
    )
    .map(|(rendered, _)| rendered)
}

pub(crate) fn render_work_item_candidates_with_evidence<'a>(
    projection: &'a ContextWorkQueue,
    displayed_work_item_id: Option<&str>,
    completion_reports: impl Fn(&'a WorkItemRecord) -> Option<CompletionReport<'a>>,
    plan_observations: &dyn PlanArtifactLookup,
) -> Option<(String, Vec<RenderedWorkItemCandidateEvidence>)> {
    let mut lines = vec!["Work item candidates by scheduler ranking:".to_string()];
    let mut rendered_bytes = lines[0].len();
    let mut evidence = Vec::new();
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Triggered work items:",
        &projection.triggered_blocked,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Focused runnable work items:",
        projection.current_runnable.as_slice(),
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Queued runnable work items:",
        &projection.queued_runnable,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Parked/Yielded work items:",
        &projection.yielded,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Waiting for operator:",
        &projection.waiting_for_operator,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Waiting on tasks:",
        &projection.waiting_on_tasks,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Blocked work items:",
        &projection.blocked,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Completing work items:",
        &projection.completing,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    append_candidate_group(
        &mut lines,
        &mut rendered_bytes,
        &mut evidence,
        "Recently completed work items:",
        &projection.completed_recent,
        displayed_work_item_id,
        &completion_reports,
        plan_observations,
    );
    if lines.len() == 1 {
        return None;
    }
    Some((lines.join("\n"), evidence))
}

#[allow(clippy::too_many_arguments)]
fn append_candidate_group<'a>(
    lines: &mut Vec<String>,
    rendered_bytes: &mut usize,
    evidence: &mut Vec<RenderedWorkItemCandidateEvidence>,
    title: &str,
    items: &'a [WorkItemSchedulingProjection],
    displayed_work_item_id: Option<&str>,
    completion_reports: &impl Fn(&'a WorkItemRecord) -> Option<CompletionReport<'a>>,
    plan_observations: &dyn PlanArtifactLookup,
) {
    if items.is_empty() {
        return;
    }
    let items = items
        .iter()
        .filter(|item| Some(item.record().id.as_str()) != displayed_work_item_id)
        .collect::<Vec<_>>();
    if items.is_empty() {
        return;
    }
    let mut title_pushed = false;
    let push_line = |lines: &mut Vec<String>, rendered_bytes: &mut usize, line: String| -> usize {
        let start = *rendered_bytes + 1;
        *rendered_bytes = start + line.len();
        lines.push(line);
        start
    };
    for item in items {
        let record = item.record();
        let completion_report = if record.state == holon_domain::WorkItemState::Completed {
            let report = completion_reports(record);
            if report.is_none() {
                continue;
            }
            report
        } else {
            None
        };
        if !title_pushed {
            push_line(lines, rendered_bytes, title.to_string());
            title_pushed = true;
        }
        let view = match item.candidate_class {
            WorkItemCandidateClass::TriggeredBlocked => "triggered_blocked",
            WorkItemCandidateClass::QueuedRunnable => "queued_runnable",
            WorkItemCandidateClass::Yielded => "yielded",
            WorkItemCandidateClass::WaitingForOperator => "waiting_for_operator",
            WorkItemCandidateClass::Blocked
                if item.scheduling_state == holon_domain::WorkItemSchedulingState::WaitingTask =>
            {
                "waiting_task"
            }
            WorkItemCandidateClass::Blocked => "blocked",
            WorkItemCandidateClass::Completing => "completing",
            WorkItemCandidateClass::CompletedRecent => "completed_recent",
            WorkItemCandidateClass::CurrentRunnable => "current_runnable",
        };
        let mut summary = format!("- [{view}] {} :: {}", record.id, record.objective);
        if let Some(todo) = item.current_todo.as_ref() {
            summary.push_str(&format!(" :: current_todo={}", todo.text));
        }
        if let Some(triggered_at) = item.last_triggered_at {
            summary.push_str(&format!(" :: last_triggered_at={triggered_at}"));
        }
        if let Some(blocked_by) = record.blocked_by.as_deref() {
            summary.push_str(&format!(" :: blocked_by={blocked_by}"));
        }
        for wait in item.active_wait_conditions.iter().take(4) {
            summary.push_str(&format!(
                " :: waiting_for={}",
                bounded_inline(&wait.waiting_for, 180)
            ));
        }
        let start_byte = push_line(lines, rendered_bytes, summary);
        let completion_brief_id = completion_report
            .and_then(|report| report.brief_id)
            .map(str::to_owned);
        let mut completion_brief_start_byte = None;
        if let Some(report) = completion_report {
            if let Some(brief_id) = report.brief_id {
                completion_brief_start_byte = Some(push_line(
                    lines,
                    rendered_bytes,
                    format!("  - Result ref: brief:{brief_id}"),
                ));
            }
            push_line(
                lines,
                rendered_bytes,
                format!(
                    "  - Completion summary: {}",
                    truncate_text(
                        &report.text.replace('\n', " "),
                        COMPLETION_SUMMARY_CHAR_LIMIT
                    )
                ),
            );
        }
        evidence.push(RenderedWorkItemCandidateEvidence {
            start_byte,
            work_item_id: record.id.clone(),
            completion_brief_id,
            completion_brief_start_byte,
        });
        if let Some(plan_ref) = render_work_item_plan_ref(record, plan_observations) {
            push_line(lines, rendered_bytes, format!("  - {plan_ref}"));
        }
    }
}

fn render_work_item_plan_artifact_lines(
    plan_artifact: Option<&WorkItemPlanArtifact>,
    prefix: &str,
) -> Vec<String> {
    let Some(plan_artifact) = plan_artifact else {
        return Vec::new();
    };
    let preview_indent = " ".repeat(prefix.chars().count());
    let mut lines = vec![
        format!("{prefix}Plan artifact: {}", plan_artifact.path.display()),
        format!(
            "{prefix}Plan preview complete: {}",
            plan_artifact.preview_complete
        ),
    ];
    if !plan_artifact.preview.is_empty() {
        lines.push(format!("{prefix}Plan preview:"));
        lines.extend(
            plan_artifact
                .preview
                .lines()
                .map(|line| format!("{preview_indent}{line}")),
        );
    }
    lines
}

fn render_work_item_plan_ref(
    work_item: &WorkItemRecord,
    plan_observations: &dyn PlanArtifactLookup,
) -> Option<String> {
    if let Some(artifact) = work_item.plan_artifact.as_ref() {
        return Some(format!("Plan ref: {}", artifact.path.display()));
    }

    plan_observations
        .plan(&work_item.id)
        .map(|artifact| format!("Plan ref: {}", artifact.path.display()))
}

#[cfg(test)]
mod tests;
