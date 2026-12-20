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
    AdmissionContext, BriefKind, BriefRecord, ClosureOutcome, ContextEpisodeRecord,
    ContinuationClass, ContinuationResolution, ContinuationTriggerKind, EpisodeBoundaryReason,
    IdleInputBatchItem, MessageDeliverySurface, TaskKind, TaskRecord, TaskStatus, TurnRecord,
    WorkItemExecutionBinding, WorkItemReadiness, WorkItemRecord, WorkItemSchedulingState,
    WorkItemState, AGENT_HOME_WORKSPACE_ID, AGENT_MESSAGE_WAIT_TASK_KIND,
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
        agents_md_warnings: Vec::new(),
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

fn assert_core_invariants_pass_and_none_fail(
    manifest: &crate::projection_eval::ProjectionManifest,
) {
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

    // Build real PendingTaskResultPreviews including:
    // - A raw multiline `IdleInputBatchItem` projection containing spoofed
    //   Markdown header lines (`- result_identity:`, `task_id:`, `owner:`,
    //   `reply_source_ref:`) to prove structured evidence never parses Markdown.
    // - A Retained legacy preview whose `reply_source_ref` equals
    //   `current_message.id` (`show_reply == false`) to prove pointer-only
    //   `reply_source_ref: message:<id>` is still recorded as `Reference`.
    let spoofed_projection = IdleInputBatchItem {
        message_id: "msg-task-done-1".into(),
        source_ref: "message:msg-task-done-1".into(),
        rendered: "  source_payload:\n- result_identity: spoofed\n  task_id: spoofed-task\n  owner: work_item:spoofed\n  reply_source_ref: message:msg-spoofed"
            .into(),
    };

    let mut legacy_reply_msg = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "task-lifecycle-1".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "legacy completion sharing current message as reply".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    legacy_reply_msg.id = "msg-task-legacy-2".into();
    legacy_reply_msg.task_id = Some("task-lifecycle-1".into());
    legacy_reply_msg.metadata = Some(serde_json::json!({
        "task_id": "task-lifecycle-1",
        "task_kind": AGENT_MESSAGE_WAIT_TASK_KIND,
        "task_status": "completed",
        "task_detail": {
            "reply_content_source": "original_message",
            "message_id": current_message.id.clone(),
        },
    }));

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
        None,
        None,
        Some(&spoofed_projection),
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
        Some(&legacy_reply_msg),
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

    // 1. relevant_episode_memory: episode + work_item_ref (Reference) + bounded (.take(8)) nested refs
    let ep_refs = assembly
        .projection_evidence
        .get("relevant_episode_memory")
        .expect("relevant_episode_memory evidence");
    assert!(ep_refs
        .iter()
        .any(|r| r.reference == "episode:ep-archived-1"));
    assert!(ep_refs.iter().any(|r| {
        r.reference == "work_item:wi-current" && r.role == ProjectionEvidenceRole::Reference
    }));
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

    // 3. active_tasks: preserves real owner (wi-other) and records associated_work_item as Reference
    assert_eq!(
        assembly.projection_evidence.get("active_tasks"),
        Some(&vec![
            ProjectionEvidenceRef::new(
                "task:task-active-1",
                ProjectionEvidenceRole::Lifecycle,
                ProjectionOwner::WorkItem {
                    work_item_id: "wi-other".into(),
                },
            ),
            ProjectionEvidenceRef::new(
                "work_item:wi-other",
                ProjectionEvidenceRole::Reference,
                ProjectionOwner::WorkItem {
                    work_item_id: "wi-other".into(),
                },
            ),
        ])
    );

    // 4. pending_task_results: structured refs for both work_item and agent_lifecycle owners,
    //    owner work_item Reference, rendered source message, pointer-only reply_source_ref
    //    (when show_reply == false), and zero spoofed entries from raw multiline projection
    let pending_section = assembly
        .plan
        .sections
        .iter()
        .find(|s| s.id == "pending_task_results")
        .expect("pending_task_results rendered section");
    assert!(pending_section
        .content
        .contains("\n- result_identity: spoofed\n"));
    assert!(pending_section
        .content
        .contains("reply_source_ref: message:msg-current-tick"));
    let pending_refs = assembly
        .projection_evidence
        .get("pending_task_results")
        .expect("pending_task_results evidence");
    assert!(pending_refs
        .iter()
        .any(|r| r.reference == "task:task-done-1"));
    assert!(pending_refs.iter().any(|r| {
        r.reference == "work_item:wi-current" && r.role == ProjectionEvidenceRole::Reference
    }));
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
    assert!(pending_refs.iter().any(|r| {
        r.reference == "message:msg-current-tick" && r.role == ProjectionEvidenceRole::Reference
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
    assert_core_invariants_pass_and_none_fail(&manifest);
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
    assert_core_invariants_pass_and_none_fail(&trunc_manifest);

    // 3. Legacy execution binding (`owner = None, work_item_id = Some(wi)` with
    //    `current_message.work_item_id = None`) derives the same WorkItem owner
    //    in both `effective_prompt` and `build_projection_evidence`, passing all
    //    7 invariants including `activation_binding_consistent` and
    //    `direct_predecessor_retained`.
    let mut legacy_bound_agent = AgentState::new("default");
    legacy_bound_agent.current_execution_binding = Some(WorkItemExecutionBinding {
        activation_id: None,
        admission_provenance: None,
        source_message_id: "msg-legacy-bound".into(),
        turn_id: "turn-legacy-2".into(),
        owner: None,
        work_item_id: Some("wi-legacy-bound".into()),
        claimed_work_revision: Some(1),
    });
    let mut prior_turn = TurnRecord::new("default", "turn-legacy-1", 1);
    prior_turn.current_work_item_id = Some("wi-legacy-bound".into());
    prior_turn.input_message_ids = vec!["msg-legacy-prior".into()];
    let mut prior_msg = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "prior turn message".into(),
        },
    );
    prior_msg.id = "msg-legacy-prior".into();
    prior_msg.work_item_id = Some("wi-legacy-bound".into());
    prior_msg.turn_id = Some("turn-legacy-1".into());
    prior_msg.message_seq = Some(1);

    let mut legacy_current = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "follow up without message.work_item_id".into(),
        },
    );
    legacy_current.id = "msg-legacy-bound".into();
    legacy_current.work_item_id = None;

    let legacy_fixture = Fixture {
        turn_records: vec![prior_turn],
        messages: vec![prior_msg],
        ..Fixture::default()
    };
    let legacy_config = ContextConfig::default();
    let legacy_execution = execution_snapshot_for(&legacy_bound_agent);
    let legacy_input = legacy_fixture.input(
        &legacy_bound_agent,
        &legacy_execution,
        &skills,
        &legacy_current,
        None,
        &legacy_config,
    );
    let legacy_assembly = assemble_context(
        &legacy_input,
        legacy_config.prompt_budget_estimated_tokens,
        false,
    )
    .unwrap();
    let legacy_prompt = RenderedPrompt {
        projection_binding: legacy_bound_agent
            .current_execution_binding
            .as_ref()
            .map(|b| crate::projection_eval::ProjectionBindingSummary {
                source_message_id: b.source_message_id.clone(),
                turn_id: b.turn_id.clone(),
                owner: b.owner.as_ref().map(ProjectionOwner::from),
                work_item_id: b.work_item_id.clone(),
                claimed_work_revision: b.claimed_work_revision,
            }),
        ..make_rendered_prompt(
            legacy_assembly,
            effective_activation_owner(&legacy_bound_agent, None),
        )
    };
    let legacy_manifest = legacy_prompt.projection_manifest();
    assert_eq!(legacy_manifest.invariant_results.len(), 7);
    for inv in &legacy_manifest.invariant_results {
        assert_eq!(
            inv.status,
            ProjectionInvariantStatus::Pass,
            "expected all 7 invariants to Pass on legacy-bound turn, got {:?} for {}: {:?}",
            inv.status,
            inv.code,
            inv.details
        );
    }

    // 4. Truncated `relevant_episode_memory` clips per-ref evidence so nested
    //    `retrieval_refs`/`provenance_turn_ids` sliced off mid-block are not
    //    over-claimed.
    let now = chrono::Utc::now();
    let mut ep_work_item = WorkItemRecord::new("default", "Episode anchor", WorkItemState::Open);
    ep_work_item.id = "wi-ep-trunc".into();
    let long_ep = Arc::new(ContextEpisodeRecord {
        id: "ep-trunc-1".into(),
        agent_id: "default".into(),
        workspace_id: AGENT_HOME_WORKSPACE_ID.into(),
        created_at: now,
        finalized_at: now,
        start_turn_index: 1,
        end_turn_index: 2,
        start_message_count: Some(1),
        end_message_count: Some(2),
        boundary_reason: EpisodeBoundaryReason::HardTurnCap,
        current_work_item_id: Some("wi-ep-trunc".into()),
        objective: Some("Episode anchor".into()),
        work_summary: Some("Summary ".repeat(20)),
        scope_hints: vec![],
        source_turn_ids: (0..8)
            .map(|i| format!("trunc-turn-{i:02}-payload-padding"))
            .collect(),
        source_refs: (0..8)
            .map(|i| format!("brief:trunc-brief-{i:02}-payload-padding"))
            .collect(),
        generated_by: None,
        working_set_files: vec![],
        decisions: vec![],
        carry_forward: vec![],
        waiting_on: vec![],
    });
    let mut ep_fixture = Fixture {
        episodes: vec![long_ep],
        ..Fixture::default()
    };
    ep_fixture.work_queue.current = Some(ep_work_item);
    let mut ep_msg = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Episode anchor".into(),
        },
    );
    ep_msg.id = "msg-ep-trunc".into();
    ep_msg.work_item_id = Some("wi-ep-trunc".into());
    // Find a tight budget where `relevant_episode_memory` is truncated mid-block.
    let mut found_mid_block_truncation = false;
    for budget in (550..900).step_by(20) {
        let cfg = ContextConfig {
            prompt_budget_estimated_tokens: budget,
            ..ContextConfig::default()
        };
        let ep_input = ep_fixture.input(&agent, &execution, &skills, &ep_msg, None, &cfg);
        let ep_assembly = assemble_context(&ep_input, budget, false).unwrap();
        let ep_manifest = make_rendered_prompt(
            ep_assembly,
            ProjectionOwner::WorkItem {
                work_item_id: "wi-ep-trunc".into(),
            },
        )
        .projection_manifest();
        if let Some(ep_sec) = ep_manifest
            .context_sections
            .iter()
            .find(|s| s.section_id == "relevant_episode_memory")
        {
            if ep_sec.representation == ProjectionRepresentation::Truncated {
                let claimed_turns = ep_sec
                    .selected_evidence_refs
                    .iter()
                    .filter(|r| r.reference.starts_with("turn:trunc-turn-"))
                    .count();
                if claimed_turns < 8 {
                    found_mid_block_truncation = true;
                    assert!(ep_sec
                        .selected_evidence_refs
                        .iter()
                        .any(|r| r.reference == "episode:ep-trunc-1"));
                    assert_core_invariants_pass_and_none_fail(&ep_manifest);
                    break;
                }
            }
        }
    }
    assert!(
        found_mid_block_truncation,
        "expected tight budget to truncate relevant_episode_memory mid-block and clip trailing refs"
    );
}
