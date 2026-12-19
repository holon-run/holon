use super::*;
use crate::{
    effective_prompt::RenderedPrompt,
    projection_eval::{
        ProjectionEvidenceRole, ProjectionInvariantStatus, ProjectionOwner,
        ProjectionRepresentation,
    },
    render::task_results::{
        pending_task_result_preview, render_pending_task_result_previews_with_evidence,
        TaskResultHeader,
    },
    PromptCacheIdentity,
};
use holon_domain::{
    execution_protocol::TaskRejoinSource,
    work_item_scheduling::{WorkItemCandidateClass, WorkItemFocus, WorkItemSchedulingReasonCode},
    BriefKind, BriefRecord, ClosureOutcome, ContextEpisodeRecord, ContinuationClass,
    ContinuationResolution, ContinuationTriggerKind, EpisodeBoundaryReason, TaskKind, TaskRecord,
    TaskStatus, TurnRecord, WorkItemReadiness, WorkItemRecord, WorkItemSchedulingState,
    WorkItemState, AGENT_HOME_WORKSPACE_ID,
};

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

fn candidate_projection(
    item: WorkItemRecord,
    candidate_class: WorkItemCandidateClass,
    focus: WorkItemFocus,
) -> WorkItemSchedulingProjection {
    WorkItemSchedulingProjection {
        work_item: item,
        scheduling_state: WorkItemSchedulingState::Runnable,
        readiness: WorkItemReadiness::Runnable,
        candidate_class,
        focus,
        is_current: false,
        is_runnable: candidate_class == WorkItemCandidateClass::QueuedRunnable,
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

fn assert_all_invariants_pass(manifest: &crate::projection_eval::ProjectionManifest) {
    for result in &manifest.invariant_results {
        assert_ne!(
            result.status,
            ProjectionInvariantStatus::Fail,
            "invariant {} failed: {:?}",
            result.code,
            result.details
        );
    }
    for required in [
        "prompt_budget_respected",
        "current_input_retained",
        "canonical_evidence_unique",
        "evidence_owner_consistent",
        "section_representation_exclusive",
    ] {
        let found = manifest
            .invariant_results
            .iter()
            .find(|result| result.code == required)
            .unwrap_or_else(|| panic!("missing invariant {required}"));
        assert_eq!(
            found.status,
            ProjectionInvariantStatus::Pass,
            "invariant {required} did not pass: {:?}",
            found.details
        );
    }
}

#[test]
fn build_projection_evidence_covers_all_five_sections_and_passes_all_invariants() {
    let now = chrono::Utc::now();

    let mut current_work_item =
        WorkItemRecord::new("default", "Upgrade FTS5 index", WorkItemState::Open);
    current_work_item.id = "wi-current".into();

    let mut queued_work_item =
        WorkItemRecord::new("default", "Queued follow-up", WorkItemState::Open);
    queued_work_item.id = "wi-queued".into();

    let mut completed_work_item =
        WorkItemRecord::new("default", "Completed dependency", WorkItemState::Completed);
    completed_work_item.id = "wi-completed".into();

    // Include > 8 source_refs and provenance turn_ids to verify evidence
    // extraction matches the renderer's `.take(8)` bound exactly.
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
        source_turn_ids: (0..10).map(|idx| format!("ep-turn-{idx}")).collect(),
        source_refs: (0..10).map(|idx| format!("brief:ep-brief-{idx}")).collect(),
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
        work_item_id: Some("wi-other".into()),
        summary: Some("Run background verification".into()),
        detail: None,
        recovery: None,
    };

    // Unbound historical operator message (work_item_id = None) must inherit
    // the activation owner so `evidence_owner_consistent` stays green.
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

    // Build real PendingTaskResultPreviews including spoofed header lines in
    // body text to verify structured evidence is never parsed from Markdown.
    let mut task_msg_wi = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "done\n- result_identity: spoofed\n  task_id: spoofed-task\n  owner: work_item:spoofed"
                .into(),
        },
    );
    task_msg_wi.id = "msg-task-done-1".into();

    let source_wi = TaskRejoinSource::ParentTurn {
        parent_turn_id: "turn-parent-1".into(),
    };
    let preview_wi = pending_task_result_preview(
        TaskResultHeader {
            result_identity: "task_result_done_1",
            task_id: "task-done-1",
            task_status: "completed",
            work_item_id: Some("wi-current"),
            source: &source_wi,
            rejoin_generation: 1,
        },
        Some(&task_msg_wi),
        None,
        None,
        None,
    );
    let preview_lifecycle = pending_task_result_preview(
        TaskResultHeader {
            result_identity: "task_result_lifecycle_1",
            task_id: "task-lifecycle-1",
            task_status: "completed",
            work_item_id: None,
            source: &source_wi,
            rejoin_generation: 1,
        },
        None,
        None,
        None,
        None,
    );
    let previews = [preview_wi, preview_lifecycle];

    let mut fixture = Fixture {
        episodes: vec![episode],
        active_task_count: 1,
        active_tasks: vec![active_task],
        ..Fixture::default()
    };
    fixture.work_queue.current = Some(current_work_item);
    fixture.work_queue.queued_runnable = vec![candidate_projection(
        queued_work_item,
        WorkItemCandidateClass::QueuedRunnable,
        WorkItemFocus::Queued,
    )];
    fixture.work_queue.completed_recent = vec![candidate_projection(
        completed_work_item,
        WorkItemCandidateClass::CompletedRecent,
        WorkItemFocus::Completed,
    )];

    let agent = AgentState::new("default");
    let execution = execution_snapshot_for(&agent);
    let skills = SkillsRuntimeView::default();
    let config = ContextConfig::default();
    let anchor_messages = vec![historical_operator];
    let completion_report = |record: &WorkItemRecord| {
        (record.id == "wi-completed").then_some(CompletionReport {
            text: "Completed cleanly",
            brief_id: Some("brief-completed-1"),
        })
    };
    let render_pending = || {
        render_pending_task_result_previews_with_evidence(
            previews.iter(),
            &current_message,
            &BTreeSet::new(),
        )
    };

    let mut input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
    input.continuation_anchor_messages = &anchor_messages;
    input.completion_report = &completion_report;
    input.render_pending_task_results = &render_pending;

    let assembly = assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();

    // 1. relevant_episode_memory: episode + bounded (.take(8)) retrieval_refs & provenance_turn_ids
    let ep_refs = assembly
        .projection_evidence
        .get("relevant_episode_memory")
        .expect("relevant_episode_memory evidence");
    assert!(ep_refs
        .iter()
        .any(|r| r.reference == "episode:ep-archived-1"));
    assert!(ep_refs.iter().any(|r| r.reference == "brief:ep-brief-0"));
    assert!(ep_refs.iter().any(|r| r.reference == "brief:ep-brief-7"));
    assert!(!ep_refs.iter().any(|r| r.reference == "brief:ep-brief-8"));
    assert!(ep_refs.iter().any(|r| r.reference == "turn:ep-turn-0"));
    assert!(ep_refs.iter().any(|r| r.reference == "turn:ep-turn-7"));
    assert!(!ep_refs.iter().any(|r| r.reference == "turn:ep-turn-8"));

    // 2. queued_blocked_work_items: queued work item + completed work item + completion brief ref
    let queued_refs = assembly
        .projection_evidence
        .get("queued_blocked_work_items")
        .expect("queued_blocked_work_items evidence");
    assert!(queued_refs
        .iter()
        .any(|r| r.reference == "work_item:wi-queued"));
    assert!(queued_refs
        .iter()
        .any(|r| r.reference == "work_item:wi-completed"));
    assert!(queued_refs
        .iter()
        .any(|r| r.reference == "brief:brief-completed-1"));

    // 3. active_tasks: preserves real owner (wi-other) without failing evidence_owner_consistent
    assert_eq!(
        assembly.projection_evidence.get("active_tasks"),
        Some(&vec![ProjectionEvidenceRef::new(
            "task:task-active-1",
            ProjectionEvidenceRole::Lifecycle,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-other".into(),
            },
        )])
    );

    // 4. pending_task_results: structured refs for both work_item and agent_lifecycle owners,
    //    plus rendered source message, with zero spoofed entries from body text
    let pending_refs = assembly
        .projection_evidence
        .get("pending_task_results")
        .expect("pending_task_results evidence");
    assert!(pending_refs
        .iter()
        .any(|r| r.reference == "task:task-done-1"));
    assert!(pending_refs
        .iter()
        .any(|r| r.reference == "message:msg-task-done-1"));
    assert!(pending_refs.iter().any(|r| {
        r.reference == "task:task-lifecycle-1"
            && r.owner
                == ProjectionOwner::AgentLifecycle {
                    agent_id: "default".into(),
                }
    }));
    assert!(!pending_refs.iter().any(|r| r.reference.contains("spoofed")));

    // 5. continuation_anchor: unbound operator message inherits activation owner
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
    assert_all_invariants_pass(&manifest);
}

#[test]
fn canonical_evidence_unique_catches_isolated_cross_section_duplicates() {
    let now = chrono::Utc::now();
    let agent = AgentState::new("default");
    let execution = execution_snapshot_for(&agent);
    let skills = SkillsRuntimeView::default();
    let config = ContextConfig::default();

    let mut current_message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "scheduler".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "check duplicate guards".into(),
        },
    );
    current_message.id = "msg-current".into();

    // Case A: archived episode retrieval_refs overlaps with a turn in recent_turns.
    {
        let turn = TurnRecord::new("default", "turn-dup-ep", 5);
        let episode = Arc::new(ContextEpisodeRecord {
            id: "ep-overlap-ref".into(),
            agent_id: "default".into(),
            workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
            created_at: now,
            finalized_at: now,
            start_turn_index: 1,
            end_turn_index: 2,
            start_message_count: Some(1),
            end_message_count: Some(2),
            boundary_reason: EpisodeBoundaryReason::HardTurnCap,
            current_work_item_id: None,
            objective: Some("check duplicate guards".into()),
            work_summary: Some("check duplicate guards".into()),
            scope_hints: vec![],
            source_turn_ids: vec!["turn-dup-ep".into()],
            source_refs: vec!["turn:turn-dup-ep".into()],
            generated_by: None,
            working_set_files: vec![],
            decisions: vec![],
            carry_forward: vec![],
            waiting_on: vec![],
        });
        let fixture = Fixture {
            turn_records: vec![turn],
            episodes: vec![episode],
            ..Fixture::default()
        };
        let input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
        let assembly =
            assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();
        let manifest = make_rendered_prompt(
            assembly,
            ProjectionOwner::LegacyUnbound {
                agent_id: "default".into(),
            },
        )
        .projection_manifest();
        let unique = manifest
            .invariant_results
            .iter()
            .find(|r| r.code == "canonical_evidence_unique")
            .unwrap();
        assert_eq!(unique.status, ProjectionInvariantStatus::Fail);
        assert!(unique
            .details
            .iter()
            .any(|detail| detail.contains("turn:turn-dup-ep")));
    }

    // Case B: completed recent work item's `Result ref: brief:<id>` collides with `recent_turns`.
    {
        let mut completed =
            WorkItemRecord::new("default", "Done work item", WorkItemState::Completed);
        completed.id = "wi-done-dup".into();
        let mut brief = BriefRecord::new("default", BriefKind::Result, "done", None, None);
        brief.id = "brief-dup-1".into();
        let mut turn = TurnRecord::new("default", "turn-brief-1", 1);
        turn.produced_brief_ids = vec!["brief-dup-1".into()];

        let mut fixture = Fixture {
            turn_records: vec![turn],
            briefs: vec![brief],
            ..Fixture::default()
        };
        fixture.work_queue.completed_recent = vec![candidate_projection(
            completed,
            WorkItemCandidateClass::CompletedRecent,
            WorkItemFocus::Completed,
        )];
        let completion_report = |_: &WorkItemRecord| {
            Some(CompletionReport {
                text: "Done summary",
                brief_id: Some("brief-dup-1"),
            })
        };
        let mut input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
        input.completion_report = &completion_report;
        let assembly =
            assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();
        let manifest = make_rendered_prompt(
            assembly,
            ProjectionOwner::LegacyUnbound {
                agent_id: "default".into(),
            },
        )
        .projection_manifest();
        let unique = manifest
            .invariant_results
            .iter()
            .find(|r| r.code == "canonical_evidence_unique")
            .unwrap();
        assert_eq!(unique.status, ProjectionInvariantStatus::Fail);
        assert!(unique
            .details
            .iter()
            .any(|detail| detail.contains("brief:brief-dup-1")));
    }

    // Case C: pending_task_results renders source message already present in recent_turns
    // (isolated without work_refs or active_tasks).
    {
        let mut dup_msg = MessageEnvelope::new(
            "default",
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "task".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "task completed output".into(),
            },
        );
        dup_msg.id = "msg-pending-dup".into();
        dup_msg.turn_id = Some("turn-pending-1".into());
        let mut turn = TurnRecord::new("default", "turn-pending-1", 1);
        turn.input_message_ids = vec![dup_msg.id.clone()];

        let source = TaskRejoinSource::ParentTurn {
            parent_turn_id: "turn-pending-1".into(),
        };
        let preview = pending_task_result_preview(
            TaskResultHeader {
                result_identity: "task_result_msg_dup",
                task_id: "task-msg-dup",
                task_status: "completed",
                work_item_id: None,
                source: &source,
                rejoin_generation: 1,
            },
            Some(&dup_msg),
            None,
            None,
            None,
        );
        let previews = [preview];
        let render_pending = || {
            render_pending_task_result_previews_with_evidence(
                previews.iter(),
                &current_message,
                &BTreeSet::new(),
            )
        };
        let fixture = Fixture {
            turn_records: vec![turn],
            messages: vec![dup_msg],
            ..Fixture::default()
        };
        let mut input = fixture.input(&agent, &execution, &skills, &current_message, None, &config);
        input.render_pending_task_results = &render_pending;
        let assembly =
            assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();
        let manifest = make_rendered_prompt(
            assembly,
            ProjectionOwner::LegacyUnbound {
                agent_id: "default".into(),
            },
        )
        .projection_manifest();
        let unique = manifest
            .invariant_results
            .iter()
            .find(|r| r.code == "canonical_evidence_unique")
            .unwrap();
        assert_eq!(unique.status, ProjectionInvariantStatus::Fail);
        assert!(unique
            .details
            .iter()
            .any(|detail| detail.contains("message:msg-pending-dup")));
    }

    // Case D: ResumeOverride full continuation_anchor overlaps with recent_turns message.
    {
        let mut op_msg = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "Original operator objective".into(),
            },
        );
        op_msg.id = "msg-override-dup".into();
        op_msg.message_seq = Some(1);
        op_msg.turn_id = Some("turn-op-1".into());
        let mut turn = TurnRecord::new("default", "turn-op-1", 1);
        turn.input_message_ids = vec![op_msg.id.clone()];
        let continuation = ContinuationResolution {
            trigger_kind: ContinuationTriggerKind::SystemTick,
            class: ContinuationClass::ResumeOverride,
            prior_closure_outcome: ClosureOutcome::Waiting,
            prior_waiting_reason: None,
            matched_waiting_reason: false,
            model_reentry: true,
            evidence: Vec::new(),
        };
        let fixture = Fixture {
            turn_records: vec![turn],
            messages: vec![op_msg],
            ..Fixture::default()
        };
        let input = fixture.input(
            &agent,
            &execution,
            &skills,
            &current_message,
            Some(&continuation),
            &config,
        );
        let assembly =
            assemble_context(&input, config.prompt_budget_estimated_tokens, false).unwrap();
        let manifest = make_rendered_prompt(
            assembly,
            ProjectionOwner::LegacyUnbound {
                agent_id: "default".into(),
            },
        )
        .projection_manifest();
        let unique = manifest
            .invariant_results
            .iter()
            .find(|r| r.code == "canonical_evidence_unique")
            .unwrap();
        assert_eq!(unique.status, ProjectionInvariantStatus::Fail);
        assert!(unique
            .details
            .iter()
            .any(|detail| detail.contains("message:msg-override-dup")));
    }
}

#[test]
fn omitted_recent_turns_and_truncated_queued_items_keep_evidence_accurate() {
    let agent = AgentState::new("default");
    let execution = execution_snapshot_for(&agent);
    let skills = SkillsRuntimeView::default();

    let mut op_msg = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Operator instruction with long payload ".repeat(60),
        },
    );
    op_msg.id = "msg-op-omitted-recent".into();
    op_msg.message_seq = Some(1);
    op_msg.turn_id = Some("turn-op-1".into());
    let mut turn = TurnRecord::new("default", "turn-op-1", 1);
    turn.input_message_ids = vec![op_msg.id.clone()];

    let mut current_message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "scheduler".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "tick".into(),
        },
    );
    current_message.id = "msg-tick".into();

    // Many queued work items so a tight budget truncates or omits later ones.
    let queued = (0..12)
        .map(|idx| {
            let mut item = WorkItemRecord::new(
                "default",
                &format!("Queued item {idx} {}", "details ".repeat(20)),
                WorkItemState::Open,
            );
            item.id = format!("wi-q-{idx:02}");
            candidate_projection(
                item,
                WorkItemCandidateClass::QueuedRunnable,
                WorkItemFocus::Queued,
            )
        })
        .collect::<Vec<_>>();

    let mut fixture = Fixture {
        turn_records: vec![turn],
        messages: vec![op_msg],
        ..Fixture::default()
    };
    fixture.work_queue.queued_runnable = queued;

    // 1. Very tight budget where `recent_turns` is omitted: `continuation_anchor`
    //    must still record `message:msg-op-omitted-recent` without colliding.
    let tight_config = ContextConfig {
        prompt_budget_estimated_tokens: 700,
        ..ContextConfig::default()
    };
    let input = fixture.input(
        &agent,
        &execution,
        &skills,
        &current_message,
        None,
        &tight_config,
    );
    let assembly =
        assemble_context(&input, tight_config.prompt_budget_estimated_tokens, false).unwrap();
    let manifest = make_rendered_prompt(
        assembly,
        ProjectionOwner::LegacyUnbound {
            agent_id: "default".into(),
        },
    )
    .projection_manifest();

    let recent_turns = manifest
        .context_sections
        .iter()
        .find(|s| s.section_id == "recent_turns")
        .expect("recent_turns decision");
    assert_eq!(
        recent_turns.representation,
        ProjectionRepresentation::Omitted
    );
    let anchor = manifest
        .context_sections
        .iter()
        .find(|s| s.section_id == "continuation_anchor")
        .expect("continuation_anchor decision");
    assert!(
        anchor
            .selected_evidence_refs
            .iter()
            .any(|r| r.reference == "message:msg-op-omitted-recent"),
        "continuation_anchor must carry operator evidence when recent_turns is omitted"
    );
    for required in [
        "prompt_budget_respected",
        "current_input_retained",
        "canonical_evidence_unique",
        "evidence_owner_consistent",
        "section_representation_exclusive",
    ] {
        let found = manifest
            .invariant_results
            .iter()
            .find(|result| result.code == required)
            .unwrap();
        assert_eq!(
            found.status,
            ProjectionInvariantStatus::Pass,
            "invariant {required} failed: {:?}",
            found.details
        );
    }

    // 2. Budget where `queued_blocked_work_items` is truncated: dropped items
    //    must not be over-claimed in `selected_evidence_refs`.
    let mut trunc_fixture = Fixture::default();
    trunc_fixture.work_queue.queued_runnable = (0..12)
        .map(|idx| {
            let mut item = WorkItemRecord::new(
                "default",
                &format!("Queued item {idx} {}", "details ".repeat(20)),
                WorkItemState::Open,
            );
            item.id = format!("wi-q-{idx:02}");
            candidate_projection(
                item,
                WorkItemCandidateClass::QueuedRunnable,
                WorkItemFocus::Queued,
            )
        })
        .collect();
    let trunc_config = ContextConfig {
        prompt_budget_estimated_tokens: 760,
        ..ContextConfig::default()
    };
    let trunc_input = trunc_fixture.input(
        &agent,
        &execution,
        &skills,
        &current_message,
        None,
        &trunc_config,
    );
    let trunc_assembly = assemble_context(
        &trunc_input,
        trunc_config.prompt_budget_estimated_tokens,
        false,
    )
    .unwrap();
    let trunc_manifest = make_rendered_prompt(
        trunc_assembly,
        ProjectionOwner::LegacyUnbound {
            agent_id: "default".into(),
        },
    )
    .projection_manifest();
    let queued_section = trunc_manifest
        .context_sections
        .iter()
        .find(|s| s.section_id == "queued_blocked_work_items")
        .expect("queued_blocked_work_items decision");
    assert_eq!(
        queued_section.representation,
        ProjectionRepresentation::Truncated,
        "expected truncated queued_blocked_work_items at tight budget"
    );
    assert!(
        !queued_section.selected_evidence_refs.is_empty()
            && queued_section.selected_evidence_refs.len() < 12,
        "truncated queued_blocked_work_items should claim only surviving items, got {}",
        queued_section.selected_evidence_refs.len()
    );
    assert_all_invariants_pass(&trunc_manifest);
}
