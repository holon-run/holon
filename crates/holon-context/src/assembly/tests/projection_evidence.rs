use super::*;
use crate::{
    effective_prompt::RenderedPrompt,
    projection_eval::{ProjectionEvidenceRole, ProjectionInvariantStatus, ProjectionOwner},
    PromptCacheIdentity,
};
use holon_domain::{
    work_item_scheduling::{WorkItemCandidateClass, WorkItemFocus, WorkItemSchedulingReasonCode},
    ContextEpisodeRecord, EpisodeBoundaryReason, TaskKind, TaskRecord, TaskStatus,
    WorkItemReadiness, WorkItemRecord, WorkItemRef, WorkItemRefKind, WorkItemRefStatus,
    WorkItemSchedulingState, WorkItemState, AGENT_HOME_WORKSPACE_ID,
};
use holon_provider::token_estimate::estimate_text_tokens;

fn make_rendered_prompt(assembly: ContextAssembly, owner: ProjectionOwner) -> RenderedPrompt {
    RenderedPrompt {
        cache_identity: PromptCacheIdentity {
            agent_id: "default".into(),
            prompt_cache_key: "test-key".into(),
            context_fingerprint: "test-fp".into(),
            compression_epoch: 0,
        },
        system_sections: vec![section("identity", "Test system prompt.".into())],
        context_sections: assembly.plan.sections,
        rendered_system_prompt: "Test system prompt.".into(),
        rendered_context_attachment: String::new(),
        projection_owner: owner,
        projection_binding: None,
        projection_turn_id: None,
        projection_evidence: assembly.projection_evidence,
        context_plan_evidence: assembly.plan.evidence,
    }
}

fn queued_projection(item: WorkItemRecord) -> WorkItemSchedulingProjection {
    WorkItemSchedulingProjection {
        work_item: item,
        scheduling_state: WorkItemSchedulingState::Runnable,
        readiness: WorkItemReadiness::Runnable,
        candidate_class: WorkItemCandidateClass::QueuedRunnable,
        focus: WorkItemFocus::Queued,
        is_current: false,
        is_runnable: true,
        has_active_waits: false,
        has_active_task_waits: false,
        has_triggered_waits: false,
        last_triggered_at: None,
        current_todo: None,
        active_wait_conditions: Vec::new(),
        reason_code: WorkItemSchedulingReasonCode::Runnable,
        diagnostics: Vec::new(),
    }
}

#[test]
fn build_projection_evidence_covers_all_five_sections_and_passes_uniqueness() {
    let now = chrono::Utc::now();

    let mut current_work_item =
        WorkItemRecord::new("default", "Upgrade FTS5 index", WorkItemState::Open);
    current_work_item.id = "wi-current".into();

    let mut queued_work_item =
        WorkItemRecord::new("default", "Queued follow-up", WorkItemState::Open);
    queued_work_item.id = "wi-queued".into();

    let episode = Arc::new(ContextEpisodeRecord {
        id: "ep-archived-1".into(),
        agent_id: "default".into(),
        workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
        created_at: now,
        finalized_at: now,
        start_turn_index: 1,
        end_turn_index: 2,
        start_message_count: Some(1),
        end_message_count: Some(4),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: Some("wi-current".into()),
        objective: Some("Upgrade FTS5 index".into()),
        work_summary: Some("FTS5 design notes".into()),
        scope_hints: vec![],
        source_turn_ids: vec![],
        source_refs: vec![],
        generated_by: None,
        working_set_files: vec![],
        decisions: vec![],
        carry_forward: vec![],
        waiting_on: vec![],
    });

    let active_task = TaskRecord {
        id: "task-active-1".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("wi-current".into()),
        summary: Some("Run cargo test".into()),
        detail: None,
        recovery: None,
    };

    let mut historical_operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Please finish upgrading the index".into(),
        },
    );
    historical_operator.id = "msg-hist-operator".into();
    historical_operator.message_seq = Some(1);
    historical_operator.work_item_id = Some("wi-current".into());

    let mut current_message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "scheduler".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task result wake".into(),
        },
    );
    current_message.id = "msg-current-tick".into();
    current_message.work_item_id = Some("wi-current".into());

    let pending_rendered = "\
Previously received terminal task results admitted to this execution (each result identity appears once):
- result_identity: task_result_done_1
  task_id: task-done-1
  task_status: completed
  owner: work_item:wi-current";

    let mut fixture = Fixture {
        episodes: vec![episode],
        active_task_count: 1,
        active_tasks: vec![active_task],
        ..Fixture::default()
    };
    fixture.work_queue.current = Some(current_work_item);
    fixture.work_queue.queued_runnable = vec![queued_projection(queued_work_item)];

    let agent = AgentState::new("default");
    let execution = execution_snapshot_for(&agent);
    let skills = SkillsRuntimeView::default();
    let config = ContextConfig::default();
    let anchor_messages = vec![historical_operator];

    let mut input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
    input.continuation_anchor_messages = &anchor_messages;
    let render_pending = || Some(pending_rendered.to_string());
    input.render_pending_task_results = &render_pending;

    let assembly = assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();

    assert_eq!(
        assembly.projection_evidence.get("relevant_episode_memory"),
        Some(&vec![ProjectionEvidenceRef::new(
            "episode:ep-archived-1",
            ProjectionEvidenceRole::Supporting,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-current".into(),
            },
        )])
    );
    assert_eq!(
        assembly
            .projection_evidence
            .get("queued_blocked_work_items"),
        Some(&vec![ProjectionEvidenceRef::new(
            "work_item:wi-queued",
            ProjectionEvidenceRole::WorkItemState,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-queued".into(),
            },
        )])
    );
    assert_eq!(
        assembly.projection_evidence.get("active_tasks"),
        Some(&vec![ProjectionEvidenceRef::new(
            "task:task-active-1",
            ProjectionEvidenceRole::Lifecycle,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-current".into(),
            },
        )])
    );
    assert_eq!(
        assembly.projection_evidence.get("pending_task_results"),
        Some(&vec![ProjectionEvidenceRef::new(
            "task:task-done-1",
            ProjectionEvidenceRole::Result,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-current".into(),
            },
        )])
    );
    assert_eq!(
        assembly.projection_evidence.get("continuation_anchor"),
        Some(&vec![ProjectionEvidenceRef::new(
            "message:msg-hist-operator",
            ProjectionEvidenceRole::Supporting,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-current".into(),
            },
        )])
    );

    let prompt = make_rendered_prompt(
        assembly,
        ProjectionOwner::WorkItem {
            work_item_id: "wi-current".into(),
        },
    );
    let manifest = prompt.projection_manifest();
    let unique = manifest
        .invariant_results
        .iter()
        .find(|result| result.code == "canonical_evidence_unique")
        .expect("canonical_evidence_unique invariant");
    assert_eq!(
        unique.status,
        ProjectionInvariantStatus::Pass,
        "unexpected duplicate refs: {:?}",
        unique.details
    );
    assert!(estimate_text_tokens("ok") > 0);
}

#[test]
fn canonical_evidence_unique_catches_cross_section_duplicate_projection() {
    let now = chrono::Utc::now();

    // Put the same task in both `active_tasks` and `pending_task_results`
    // (and also duplicate a work_ref) to verify `canonical_evidence_unique`
    // fails automatically.
    let mut current_work_item =
        WorkItemRecord::new("default", "Check duplicate guard", WorkItemState::Open);
    current_work_item.id = "wi-dup".into();
    current_work_item.work_refs.push(WorkItemRef {
        kind: WorkItemRefKind::Task,
        ref_id: "task:task-dup-1".into(),
        title: Some("dup task".into()),
        reason: "testing duplicate guard".into(),
        status: WorkItemRefStatus::Active,
        source_ref: Some("task:task-dup-1".into()),
        last_seen_at: now,
        metadata: serde_json::Map::new(),
    });

    let active_task = TaskRecord {
        id: "task-dup-1".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("wi-dup".into()),
        summary: Some("Active task duplicated in work_refs and pending_task_results".into()),
        detail: None,
        recovery: None,
    };

    let current_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue".into(),
        },
    );

    let pending_rendered = "\
Previously received terminal task results admitted to this execution (each result identity appears once):
- result_identity: task_result_dup_1
  task_id: task-dup-1
  task_status: completed
  owner: work_item:wi-dup";

    let mut fixture = Fixture {
        active_task_count: 1,
        active_tasks: vec![active_task],
        ..Fixture::default()
    };
    fixture.work_queue.current = Some(current_work_item);

    let agent = AgentState::new("default");
    let execution = execution_snapshot_for(&agent);
    let skills = SkillsRuntimeView::default();
    let config = ContextConfig::default();

    let mut input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
    let render_pending = || Some(pending_rendered.to_string());
    input.render_pending_task_results = &render_pending;

    let assembly = assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();
    let prompt = make_rendered_prompt(
        assembly,
        ProjectionOwner::WorkItem {
            work_item_id: "wi-dup".into(),
        },
    );
    let manifest = prompt.projection_manifest();
    let unique = manifest
        .invariant_results
        .iter()
        .find(|result| result.code == "canonical_evidence_unique")
        .expect("canonical_evidence_unique invariant");
    assert_eq!(unique.status, ProjectionInvariantStatus::Fail);
    assert!(
        unique
            .details
            .iter()
            .any(|detail| detail.contains("task:task-dup-1")),
        "expected task:task-dup-1 duplicate detail, got {:?}",
        unique.details
    );
}
