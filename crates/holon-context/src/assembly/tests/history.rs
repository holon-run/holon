use super::*;
use crate::history::{
    assistant_round_text_preview, render_recent_tool_execution_rollup,
    render_turn_record_projection_with_transcript_from_snapshot,
    render_turn_records_with_budget_from_snapshot, RecentTurnProjectionMode,
};
use holon_domain::{
    BriefKind, ToolCommandProjection, ToolContextProjection, ToolExecutionStatus, TranscriptEntry,
    TranscriptEntryKind, TurnTriggerSummary,
};

#[test]
fn recent_history_preserves_state_anchor_like_literal_transparently() {
    let entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "blocks": [{
                "type": "text",
                "text": "<state_anchor>Goal: inspect runtime</state_anchor>\nVisible result"
            }]
        }),
    );

    assert_eq!(
        assistant_round_text_preview(&entry).as_deref(),
        Some(
            "<state_anchor>Goal: inspect runtime</state_anchor>\nVisible result"
                .replace('\n', " ")
                .as_str()
        )
    );
}

#[test]
fn recent_history_preserves_state_anchor_like_literal_from_briefs() {
    let turn_id = "turn-anchor-brief";
    let mut operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Inspect the runtime.".into(),
        },
    );
    operator.turn_id = Some(turn_id.into());

    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "<state_anchor>Goal: inspect runtime</state_anchor>\nVisible brief result",
        Some(operator.id.clone()),
        None,
    );
    brief.id = "brief-anchor-brief".into();
    brief.turn_id = Some(turn_id.into());

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.input_message_ids = vec![operator.id.clone()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&operator));

    let fixture = Fixture {
        messages: vec![operator],
        briefs: vec![brief],
        ..Fixture::default()
    };
    let rendered = render_turn_record_projection_with_transcript_from_snapshot(
        &fixture,
        &turn,
        &fixture.messages,
        &fixture.briefs,
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        None,
        RecentTurnProjectionMode::Continuity,
        20_000,
    )
    .unwrap();

    assert!(rendered.contains("Visible brief result"));
    assert!(rendered.contains("<state_anchor>Goal: inspect runtime</state_anchor>"));
}

fn observed_tool(id: &str, name: &str, summary: &str, turn_id: &str) -> ToolContextProjection {
    ToolContextProjection {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_id: Some(turn_id.into()),
        turn_index: 1,
        tool_name: name.into(),
        created_at: chrono::Utc::now(),
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        summary: summary.into(),
        command: ToolCommandProjection {
            command_preview: None,
            disposition: None,
            task_id: None,
            exit_status: None,
            has_output_evidence: false,
            truncated: false,
            has_artifact: false,
        },
        batch_total: 0,
        batch_succeeded: 0,
        batch_failed: 0,
        batch_promoted: 0,
        batch_unknown: 0,
    }
}

#[test]
fn recent_turns_preserves_ordered_assistant_tool_assistant_sequence() {
    let turn_id = "turn-ordered-sequence";
    let mut operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Use the tool and explain the result.".into(),
        },
    );
    operator.turn_id = Some(turn_id.into());

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.input_message_ids = vec![operator.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&operator));
    turn.tool_execution_ids = vec!["tool-ordered".into(), "tool-unrelated".into()];

    let transcript = [
        TranscriptEntry::new(
            "default",
            TranscriptEntryKind::AssistantRound,
            Some(1),
            None,
            json!({
                "turn_id": turn_id,
                "blocks": [{"type": "text", "text": "I will check that now."}]
            }),
        ),
        TranscriptEntry::new(
            "default",
            TranscriptEntryKind::ToolResults,
            Some(1),
            None,
            json!({
                "turn_id": turn_id,
                "refs": [{
                    "tool_execution_id": "tool-ordered",
                    "tool_call_id": "call-ordered"
                }]
            }),
        ),
        TranscriptEntry::new(
            "default",
            TranscriptEntryKind::AssistantRound,
            Some(2),
            None,
            json!({
                "turn_id": turn_id,
                "blocks": [{"type": "text", "text": "The tool confirmed it."}]
            }),
        ),
    ];
    let fixture = Fixture {
        messages: vec![operator],
        tools: vec![
            observed_tool(
                "tool-ordered",
                "ExecCommand",
                "ordered tool result",
                turn_id,
            ),
            observed_tool(
                "tool-unrelated",
                "OtherTool",
                "must not be projected",
                "turn-other",
            ),
        ],
        ..Fixture::default()
    };
    let rendered = render_turn_record_projection_with_transcript_from_snapshot(
        &fixture,
        &turn,
        &fixture.messages,
        &[] as &[BriefRecord],
        &fixture.tools,
        &transcript,
        None,
        RecentTurnProjectionMode::Continuity,
        20_000,
    )
    .unwrap();

    let before = rendered.find("assistant: I will check that now.").unwrap();
    let tool = rendered.find("tool: ExecCommand").unwrap();
    let after = rendered.find("assistant: The tool confirmed it.").unwrap();
    assert!(before < tool && tool < after);
    assert_eq!(rendered.matches("tool-ordered").count(), 1);
    assert!(!rendered.contains("must not be projected"));
    assert!(!rendered.contains("tool-unrelated"));
    assert!(!rendered.contains("produced briefs:"));
    assert!(!rendered.contains("tool executions:"));
}

#[test]
fn older_turn_tool_rollup_retains_failure_and_promoted_alerts() {
    let mut success = observed_tool(
        "tool-rollup-success",
        "ExecCommand",
        "successful old command should not get alert",
        "turn-rollup",
    );
    success.command.exit_status = Some(0);
    success.command.command_preview = Some("echo ok".into());
    let mut failed = observed_tool(
        "tool-rollup-failed",
        "ExecCommand",
        "cargo test failing_path failed",
        "turn-rollup",
    );
    failed.command.exit_status = Some(101);
    failed.command.has_output_evidence = true;
    failed.command.command_preview = Some("cargo test failing_path".into());
    let mut promoted = observed_tool(
        "tool-rollup-promoted",
        "ExecCommand",
        "sleep promoted to task",
        "turn-rollup",
    );
    promoted.command.task_id = Some("task-promoted-1".into());
    promoted.command.disposition = Some("promoted_to_task".into());
    promoted.command.command_preview = Some("sleep 120".into());
    promoted.command.has_output_evidence = true;
    promoted.command.truncated = true;
    let records = [&success, &failed, &promoted];
    let rendered = render_recent_tool_execution_rollup(&records).join("\n");

    assert!(rendered.contains("total=3 success=2 error=1 promoted=1"));
    assert!(rendered.contains("refs=[tool_execution:tool-rollup-success:output"));
    assert!(rendered.contains("alert: ExecCommand status=success"));
    assert!(rendered.contains("tool_execution_id=tool-rollup-failed"));
    assert!(rendered.contains("exit_status=101"));
    assert!(rendered.contains("cmd_ref=tool_execution:tool-rollup-failed:cmd"));
    assert!(rendered.contains("stdout_ref=tool_execution:tool-rollup-failed:stdout"));
    assert!(rendered.contains("disposition=promoted_to_task"));
    assert!(rendered.contains("task_id=task-promoted-1"));
    assert!(!rendered.contains("successful old command should not get alert"));
}

#[test]
fn nearby_turns_get_larger_result_previews_than_older_turns() {
    let mut messages = Vec::new();
    let mut briefs = Vec::new();
    let mut turns = Vec::new();

    for idx in 1..=4 {
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("turn {idx} request"),
            },
        );
        let turn_id = format!("turn-nearby-{idx}");
        message.turn_id = Some(turn_id.clone());
        let tail = match idx {
            1 => "older-tail-after-compact-preview",
            2 => "nearby-two-tail-after-compact-preview",
            3 => "nearby-one-tail-after-compact-preview",
            _ => "continuity-tail-after-compact-preview",
        };
        let mut brief = BriefRecord::new(
            "default",
            BriefKind::Result,
            format!("{} {tail}", "brief prefix. ".repeat(30)),
            Some(message.id.clone()),
            None,
        );
        brief.id = format!("brief-nearby-{idx}");
        brief.turn_id = Some(turn_id.clone());
        let mut turn = TurnRecord::new("default", turn_id, idx);
        turn.input_message_ids = vec![message.id.clone()];
        turn.produced_brief_ids = vec![brief.id.clone()];
        turn.trigger = Some(TurnTriggerSummary::from_message(&message));
        messages.push(message);
        briefs.push(brief);
        turns.push(turn);
    }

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
            text: "new request".to_string(),
        },
    );

    let fixture = Fixture {
        messages,
        ..Fixture::default()
    };
    let rendered = render_turn_records_with_budget_from_snapshot(
        &fixture,
        &turns,
        &fixture.messages,
        &briefs,
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        &current_message,
        None,
        20_000,
    )
    .expect("recent turns should render");

    assert!(rendered.contains("continuity-tail-after-compact-preview"));
    assert!(rendered.contains("nearby-one-tail-after-compact-preview"));
    assert!(rendered.contains("nearby-two-tail-after-compact-preview"));
    assert!(!rendered.contains("older-tail-after-compact-preview"));
}

#[test]
fn recent_turns_inlines_latest_result_beyond_old_preview_limit() {
    let tail = "latest-result-tail-visible-after-old-preview-limit";
    let mut prior_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "derive the final principle".to_string(),
        },
    );
    prior_message.turn_id = Some("turn-latest-result-full".into());
    let mut result = BriefRecord::new(
        "default",
        BriefKind::Result,
        format!(
            "{} {tail}",
            "analysis before the final principle. ".repeat(10)
        ),
        Some(prior_message.id.clone()),
        None,
    );
    result.turn_id = Some("turn-latest-result-full".into());
    let mut turn = TurnRecord::new("default", "turn-latest-result-full", 1);
    turn.input_message_ids = vec![prior_message.id.clone()];
    turn.produced_brief_ids = vec![result.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&prior_message));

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
            text: "continue".to_string(),
        },
    );
    let result_id = result.id.clone();
    let session = AgentState::new("default");
    let fixture = Fixture {
        turn_records: vec![turn],
        messages: vec![prior_message],
        briefs: vec![result],
        ..Fixture::default()
    };
    let context = fixture
        .build_context(
            &session,
            &execution_snapshot_for(&session),
            &SkillsRuntimeView::default(),
            &current_message,
            None,
            &ContextConfig {
                prompt_budget_estimated_tokens: 8192,
                ..ContextConfig::default()
            },
        )
        .unwrap();
    let recent_turns = context
        .plan
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .expect("recent_turns section")
        .content
        .clone();

    assert!(recent_turns.contains("Result full:"));
    assert!(recent_turns.contains(tail));
    assert!(recent_turns.contains(&format!("brief_ref=brief:{result_id}")));
}

#[test]
fn build_context_folds_briefs_into_recent_turns_without_parallel_brief_section() {
    let mut prior_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "previous request".to_string(),
        },
    );
    prior_message.turn_id = Some("turn-previous".into());
    let mut ack = BriefRecord::new(
        "default",
        BriefKind::Ack,
        "Acknowledged the request. Queued work: previous request",
        Some(prior_message.id.clone()),
        None,
    );
    ack.turn_id = Some("turn-previous".into());
    let mut result = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Unique latest result content.",
        Some(prior_message.id.clone()),
        None,
    );
    result.turn_id = Some("turn-previous".into());
    let mut turn = TurnRecord::new("default", "turn-previous", 1);
    turn.input_message_ids = vec![prior_message.id.clone()];
    turn.produced_brief_ids = vec![ack.id.clone(), result.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&prior_message));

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
            text: "continue".to_string(),
        },
    );

    let session = AgentState::new("default");
    let fixture = Fixture {
        turn_records: vec![turn],
        messages: vec![prior_message],
        briefs: vec![ack, result],
        ..Fixture::default()
    };
    let built = fixture
        .build_context(
            &session,
            &execution_snapshot_for(&session),
            &SkillsRuntimeView::default(),
            &current_message,
            None,
            &ContextConfig {
                recent_messages: 4,
                recent_briefs: 4,
                prompt_budget_estimated_tokens: 8192,
                ..ContextConfig::default()
            },
        )
        .unwrap();

    let recent_turns = built
        .plan
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .expect("recent_turns section should be present");
    assert!(recent_turns
        .content
        .contains("Unique latest result content."));
    assert!(!recent_turns.content.contains("Acknowledged the request."));
    assert!(!recent_turns
        .content
        .contains("Queued work: previous request"));
    assert!(!built
        .plan
        .sections
        .iter()
        .any(|section| section.name == "recent_briefs"));
    assert!(!built
        .plan
        .sections
        .iter()
        .any(|section| section.name == "latest_result"));
}

#[test]
fn recent_turns_compacts_older_successful_tool_executions() {
    let mut older_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Inspect the old context path.".into(),
        },
    );
    older_message.turn_id = Some("turn-old-compact".into());
    let mut older_tool = observed_tool(
        "tool-old-compact",
        "ExecCommand",
        "older successful tool summary should be compacted",
        "turn-old-compact",
    );
    older_tool.command.exit_status = Some(0);
    older_tool.command.command_preview = Some("rg old_context_path src".into());
    let mut older_turn = TurnRecord::new("default", "turn-old-compact", 1);
    older_turn.input_message_ids = vec![older_message.id.clone()];
    older_turn.tool_execution_ids = vec![older_tool.id.clone()];
    older_turn.trigger = Some(TurnTriggerSummary::from_message(&older_message));

    let mut newer_message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Inspect the new context path.".into(),
        },
    );
    newer_message.turn_id = Some("turn-new-detail".into());
    let mut newer_tool = observed_tool(
        "tool-new-detail",
        "ExecCommand",
        "newer detailed tool summary remains visible",
        "turn-new-detail",
    );
    newer_tool.turn_index = 2;
    newer_tool.command.exit_status = Some(0);
    newer_tool.command.command_preview = Some("rg new_context_path src".into());
    let mut newer_turn = TurnRecord::new("default", "turn-new-detail", 2);
    newer_turn.input_message_ids = vec![newer_message.id.clone()];
    newer_turn.tool_execution_ids = vec![newer_tool.id.clone()];
    newer_turn.trigger = Some(TurnTriggerSummary::from_message(&newer_message));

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
            text: "Continue.".into(),
        },
    );
    let session = AgentState::new("default");
    let fixture = Fixture {
        turn_records: vec![older_turn, newer_turn],
        messages: vec![older_message, newer_message],
        tools: vec![older_tool, newer_tool],
        ..Fixture::default()
    };
    let context = fixture
        .build_context(
            &session,
            &execution_snapshot_for(&session),
            &SkillsRuntimeView::default(),
            &current_message,
            None,
            &ContextConfig {
                prompt_budget_estimated_tokens: 8192,
                ..ContextConfig::default()
            },
        )
        .unwrap();
    let recent_turns = context
        .plan
        .sections
        .iter()
        .find(|section| section.name == "recent_turns")
        .expect("recent_turns section")
        .content
        .clone();

    assert!(
        recent_turns.contains(
            "- summary: total=1 success=1 error=0 promoted=0 refs=[tool_execution:tool-old-compact:output]"
        ),
        "{recent_turns}"
    );
    assert!(!recent_turns.contains("older successful tool summary should be compacted"));
    assert!(!recent_turns.contains("newer detailed tool summary remains visible"));
    assert!(!recent_turns.contains("cmd_ref=tool_execution:tool-new-detail:cmd"));
    assert!(recent_turns.contains(
        "- summary: total=1 success=1 error=0 promoted=0 refs=[tool_execution:tool-new-detail:output]"
    ));
}
