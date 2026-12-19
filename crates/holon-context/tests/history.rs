use holon_context::history::{
    render_recent_turns_with_budget_from_snapshot,
    render_turn_record_projection_with_transcript_from_snapshot, RecentTurnProjectionMode,
    TurnHistoryObservations,
};
use holon_domain::{
    AuthorityClass, BriefKind, BriefRecord, ContinuationTriggerKind, IdleInputBatchItem,
    LiveInputBatchRecord, LiveInputSafePoint, MessageBody, MessageEnvelope, MessageKind,
    MessageOrigin, Priority, ToolCommandProjection, ToolContextProjection, ToolExecutionStatus,
    TranscriptEntry, TranscriptEntryKind, TurnNoBriefReason, TurnRecord, TurnReplayProvenance,
    TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
};
use serde_json::json;

struct CapturedTurn<'a> {
    owned_message_ids: &'a [&'a str],
    trigger_summary_valid: bool,
}

impl TurnHistoryObservations for CapturedTurn<'_> {
    fn message_belongs_to_turn(&self, _turn: &TurnRecord, id: &str) -> bool {
        self.owned_message_ids.contains(&id)
    }

    fn brief_text<'a>(&'a self, brief: &'a BriefRecord) -> &'a str {
        &brief.text
    }

    fn trigger_summary_valid(&self, _turn: &TurnRecord) -> bool {
        self.trigger_summary_valid
    }
}

fn recent_turn_live_follower_fixture() -> (TurnRecord, MessageEnvelope, MessageEnvelope) {
    let mut anchor = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "canonical trigger body".into(),
        },
    );
    anchor.turn_id = Some("ancestor-turn".into());
    let mut follower = anchor.clone();
    follower.id = "owned-live-follower".into();
    follower.turn_id = Some("replayed-turn".into());
    follower.body = MessageBody::Text {
        text: "owned-live-follower-body".into(),
    };
    let mut turn = TurnRecord::new("default", "replayed-turn", 2);
    turn.trigger = Some(TurnTriggerSummary::from_message(&anchor));
    turn.input_message_ids = vec![anchor.id.clone(), follower.id.clone()];
    turn.replay = Some(TurnReplayProvenance {
        source_message_id: anchor.id.clone(),
        source_turn_id: "ancestor-turn".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    let mut batch = LiveInputBatchRecord {
        activation_id: "replayed-activation".into(),
        safe_point: LiveInputSafePoint::new("original-activation", 2),
        cutoff: chrono::Utc::now(),
        max_items: 8,
        max_bytes: 24 * 1024,
        rendered_bytes: 0,
        result_identities: Vec::new(),
        ordinary_message_ids: vec![follower.id.clone()],
        items: vec![IdleInputBatchItem {
            message_id: follower.id.clone(),
            source_ref: format!("message:{}", follower.id),
            rendered: "owned-live-follower-body\n".into(),
        }],
    };
    batch.rendered_bytes = batch.rendered_text().len();
    turn.live_input_batches.push(batch);
    (turn, anchor, follower)
}

#[test]
fn recent_turns_covers_transcript_sequence_and_fallback_references() {
    let turn_id = "turn-sequence-fallbacks";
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
            text: "Run both tools and summarize them.".into(),
        },
    );
    operator.turn_id = Some(turn_id.into());

    let assistant_entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "turn_id": turn_id,
            "blocks": [{"type": "text", "text": "I ran the requested tools."}]
        }),
    );
    let tool_results_entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::ToolResults,
        Some(1),
        None,
        json!({
            "turn_id": turn_id,
            "refs": [{"tool_execution_id": "tool-sequenced"}]
        }),
    );
    let transcript = [assistant_entry.clone(), tool_results_entry];

    let mut sequenced_brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "sequenced brief preview",
        Some(operator.id.clone()),
        None,
    );
    sequenced_brief.id = "brief-sequenced".into();
    sequenced_brief.turn_id = Some(turn_id.into());
    sequenced_brief.finalizes_assistant_round_id = Some(assistant_entry.id.clone());

    let mut fallback_brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "fallback brief preview",
        Some(operator.id.clone()),
        None,
    );
    fallback_brief.id = "brief-fallback".into();
    fallback_brief.turn_id = Some(turn_id.into());

    let make_tool = |id: &str, summary: &str| ToolContextProjection {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: "ExecCommand".into(),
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
    };
    let sequenced_tool = make_tool("tool-sequenced", "sequenced tool summary");
    let unsequenced_tool = make_tool("tool-unsequenced", "unsequenced tool summary");

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.input_message_ids = vec![operator.id.clone()];
    turn.produced_brief_ids = vec![sequenced_brief.id.clone(), fallback_brief.id.clone()];
    turn.tool_execution_ids = vec![sequenced_tool.id.clone(), unsequenced_tool.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&operator));

    let rendered = render_turn_record_projection_with_transcript_from_snapshot(
        &CapturedTurn {
            owned_message_ids: &[operator.id.as_str()],
            trigger_summary_valid: true,
        },
        &turn,
        std::slice::from_ref(&operator),
        &[sequenced_brief, fallback_brief],
        &[sequenced_tool, unsequenced_tool],
        &transcript,
        None,
        RecentTurnProjectionMode::Continuity,
        20_000,
    )
    .expect("turn with transcript fallbacks should render");

    assert!(
        rendered.contains("assistant: I ran the requested tools. brief_ref=brief:brief-sequenced")
    );
    assert!(rendered.contains("tool: ExecCommand summary=sequenced tool summary"));
    assert!(rendered.contains("tool (unsequenced): ExecCommand summary=unsequenced tool summary"));
    assert!(rendered.contains("retrieval fallbacks:"));
    assert!(
        rendered.contains("result fallback: fallback brief preview brief_ref=brief:brief-fallback"),
        "{rendered}"
    );
}

#[test]
fn recent_turns_explicit_foreign_or_missing_trigger_never_uses_owned_follower() {
    for missing in [false, true] {
        let (turn, anchor, follower) = recent_turn_live_follower_fixture();
        let mut messages = vec![&follower];
        if !missing {
            messages.push(&anchor);
        }
        let rendered = render_turn_record_projection_with_transcript_from_snapshot(
            &CapturedTurn {
                owned_message_ids: &[follower.id.as_str()],
                trigger_summary_valid: missing,
            },
            &turn,
            &messages,
            &[] as &[BriefRecord],
            &[] as &[ToolContextProjection],
            &[] as &[TranscriptEntry],
            None,
            RecentTurnProjectionMode::Continuity,
            20_000,
        )
        .unwrap();
        if missing {
            assert!(
                rendered.contains("  - trigger: trusted operator input"),
                "{rendered}"
            );
        } else {
            assert!(rendered.contains("  - trigger: unavailable"), "{rendered}");
        }
        assert!(!rendered.contains("owned-live-follower"));
        assert!(!rendered.contains("canonical trigger body"));
    }
}

#[test]
fn recent_turns_owned_and_legacy_triggers_exclude_live_batch_items() {
    for case in [
        "explicit_owned",
        "legacy_no_trigger",
        "legacy_summary_without_id",
    ] {
        let (mut turn, mut anchor, follower) = recent_turn_live_follower_fixture();
        anchor.turn_id = Some(turn.turn_id.clone());
        turn.replay = None;
        turn.input_message_ids = vec![follower.id.clone(), anchor.id.clone()];
        match case {
            "explicit_owned" => {}
            "legacy_no_trigger" => {
                turn.trigger = None;
                // Item identity, not optional ordinary-message metadata, excludes live inputs.
                turn.live_input_batches[0].ordinary_message_ids.clear();
            }
            "legacy_summary_without_id" => {
                turn.trigger.as_mut().unwrap().message_id = None;
                turn.live_input_batches[0].ordinary_message_ids.clear();
            }
            _ => unreachable!(),
        }
        let rendered = render_turn_record_projection_with_transcript_from_snapshot(
            &CapturedTurn {
                owned_message_ids: &[anchor.id.as_str(), follower.id.as_str()],
                trigger_summary_valid: true,
            },
            &turn,
            &[&follower, &anchor],
            &[] as &[BriefRecord],
            &[] as &[ToolContextProjection],
            &[] as &[TranscriptEntry],
            None,
            RecentTurnProjectionMode::Continuity,
            20_000,
        )
        .unwrap();
        assert!(rendered.contains("canonical trigger body"), "case={case}");
        assert!(!rendered.contains("owned-live-follower"), "case={case}");
        assert!(
            !rendered.contains("  - trigger: unavailable"),
            "case={case}"
        );
    }
}

#[test]
fn older_recent_turn_operator_input_is_previewed_with_message_ref() {
    let long_tail = "older-operator-tail-hidden-behind-message-ref";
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
            text: format!("{} {long_tail}", "older operator input. ".repeat(40)),
        },
    );
    message.turn_id = Some("turn-old-message-preview".into());
    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "brief anchor remains visible",
        Some(message.id.clone()),
        None,
    );
    brief.turn_id = Some("turn-old-message-preview".into());
    let mut turn = TurnRecord::new("default", "turn-old-message-preview", 1);
    turn.input_message_ids = vec![message.id.clone()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&message));

    let rendered = render_turn_record_projection_with_transcript_from_snapshot(
        &CapturedTurn {
            owned_message_ids: &[message.id.as_str()],
            trigger_summary_valid: true,
        },
        &turn,
        std::slice::from_ref(&message),
        &[brief],
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        None,
        RecentTurnProjectionMode::Older,
        20_000,
    )
    .expect("older turn should render");

    assert!(rendered.contains("operator input preview:"));
    assert!(rendered.contains(&format!(
        "[truncated; full via message_ref=message:{}]",
        message.id
    )));
    assert!(!rendered.contains(long_tail));
    assert!(rendered.contains("brief_ref=brief:"));
}

#[test]
fn continuity_result_truncation_keeps_explicit_brief_ref() {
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
            text: "summarize the long result".to_string(),
        },
    );
    message.turn_id = Some("turn-long-continuity".into());
    let mut brief = BriefRecord::new(
        "default",
        BriefKind::Result,
        "long result body ".repeat(200),
        Some(message.id.clone()),
        None,
    );
    brief.id = "brief-long-continuity".into();
    brief.turn_id = Some("turn-long-continuity".into());
    let mut turn = TurnRecord::new("default", "turn-long-continuity", 1);
    turn.input_message_ids = vec![message.id.clone()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&message));

    let rendered = render_turn_record_projection_with_transcript_from_snapshot(
        &CapturedTurn {
            owned_message_ids: &[message.id.as_str()],
            trigger_summary_valid: true,
        },
        &turn,
        std::slice::from_ref(&message),
        &[brief],
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        None,
        RecentTurnProjectionMode::Continuity,
        80,
    )
    .expect("turn should render");

    assert!(rendered.contains("Result excerpt"));
    assert!(rendered.contains("[truncated; full via brief_ref=brief:brief-long-continuity]"));
}

struct OwnedByMessageTurnId;

impl TurnHistoryObservations for OwnedByMessageTurnId {
    fn message_belongs_to_turn(&self, turn: &TurnRecord, id: &str) -> bool {
        turn.input_message_ids
            .iter()
            .any(|candidate| candidate == id)
            || turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
                == Some(id)
    }

    fn brief_text<'a>(&'a self, brief: &'a BriefRecord) -> &'a str {
        &brief.text
    }

    fn trigger_summary_valid(&self, _turn: &TurnRecord) -> bool {
        true
    }
}

fn fixture_tool(id: &str, turn_id: &str, tool_name: &str, summary: &str) -> ToolContextProjection {
    ToolContextProjection {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: tool_name.into(),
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
fn low_signal_nearby_and_older_turns_fold_into_single_line_while_substantive_turns_survive() {
    let mut messages = Vec::new();
    let mut briefs = Vec::new();
    let mut tools = Vec::new();
    let mut turns = Vec::new();

    // Turn 1: substantive trusted operator request with delivered result brief.
    let mut m1 = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Start release verification".into(),
        },
    );
    m1.turn_id = Some("turn-1".into());
    m1.message_seq = Some(1);
    let mut b1 = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Started verification pipeline.",
        Some(m1.id.clone()),
        None,
    );
    b1.id = "brief-1".into();
    b1.turn_id = Some("turn-1".into());
    let mut t1 = TurnRecord::new("default", "turn-1", 1);
    t1.input_message_ids = vec![m1.id.clone()];
    t1.produced_brief_ids = vec![b1.id.clone()];
    t1.trigger = Some(TurnTriggerSummary::from_message(&m1));
    t1.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 10,
    });
    messages.push(m1);
    briefs.push(b1);
    turns.push(t1);

    // Turn 2: failed predecessor turn (no brief, no mutating tool) superseded by Turn 5 Replay.
    let mut m2 = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "CI check finished".into(),
        },
    );
    m2.turn_id = Some("turn-2".into());
    let mut t2 = TurnRecord::new("default", "turn-2", 2);
    t2.input_message_ids = vec![m2.id.clone()];
    t2.trigger = Some(TurnTriggerSummary::from_message(&m2));
    t2.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Interrupted,
        reason: Some("transient transport error".into()),
        no_brief_reason: Some(TurnNoBriefReason::Interrupted),
        completed_at: chrono::Utc::now(),
        duration_ms: 5,
    });
    messages.push(m2.clone());
    turns.push(t2);

    // Turn 3: empty SystemTick (work_item_recheck), read-only GetWorkItem only, no brief.
    let mut m3 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "work item recheck".into(),
        },
    );
    m3.turn_id = Some("turn-3".into());
    m3.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let tool3 = fixture_tool("tool-3", "turn-3", "GetWorkItem", "read work item");
    let mut t3 = TurnRecord::new("default", "turn-3", 3);
    t3.input_message_ids = vec![m3.id.clone()];
    t3.tool_execution_ids = vec![tool3.id.clone()];
    t3.trigger = Some(TurnTriggerSummary::from_message(&m3));
    t3.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: Some(TurnNoBriefReason::ToolOnlyWait),
        completed_at: chrono::Utc::now(),
        duration_ms: 5,
    });
    messages.push(m3);
    tools.push(tool3);
    turns.push(t3);

    // Turn 4: silent ToolOnlyWait (timer trigger, WaitFor tool only, no brief).
    let mut m4 = MessageEnvelope::new(
        "default",
        MessageKind::TimerTick,
        MessageOrigin::Timer {
            timer_id: "timer-1".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "poll status".into(),
        },
    );
    m4.turn_id = Some("turn-4".into());
    m4.trigger_kind = Some(ContinuationTriggerKind::TimerFire);
    let tool4 = fixture_tool("tool-4", "turn-4", "WaitFor", "still waiting");
    let mut t4 = TurnRecord::new("default", "turn-4", 4);
    t4.input_message_ids = vec![m4.id.clone()];
    t4.tool_execution_ids = vec![tool4.id.clone()];
    t4.trigger = Some(TurnTriggerSummary::from_message(&m4));
    t4.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: Some(TurnNoBriefReason::ToolOnlyWait),
        completed_at: chrono::Utc::now(),
        duration_ms: 5,
    });
    messages.push(m4);
    tools.push(tool4);
    turns.push(t4);

    // Turn 5: Replay turn superseding Turn 2 with real work (ExecCommand + Result brief).
    let mut b5 = BriefRecord::new(
        "default",
        BriefKind::Result,
        "Replayed CI check and applied fix.",
        None,
        None,
    );
    b5.id = "brief-5".into();
    b5.turn_id = Some("turn-5".into());
    let tool5 = fixture_tool("tool-5", "turn-5", "ExecCommand", "cargo test passed");
    let mut t5 = TurnRecord::new("default", "turn-5", 5);
    t5.produced_brief_ids = vec![b5.id.clone()];
    t5.tool_execution_ids = vec![tool5.id.clone()];
    t5.replay = Some(TurnReplayProvenance {
        source_message_id: m2.id.clone(),
        source_turn_id: "turn-2".into(),
        reason: "interrupted_queue_claim_reentry".into(),
        prior_terminal: None,
    });
    t5.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 20,
    });
    briefs.push(b5);
    tools.push(tool5);
    turns.push(t5);

    // Turn 6: SystemTick that ran a state-mutating tool (UpdateWorkItem) — must NOT fold.
    let mut m6 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "work item recheck mutated state".into(),
        },
    );
    m6.turn_id = Some("turn-6".into());
    m6.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let tool6 = fixture_tool("tool-6", "turn-6", "UpdateWorkItem", "advanced plan todo");
    let mut t6 = TurnRecord::new("default", "turn-6", 6);
    t6.input_message_ids = vec![m6.id.clone()];
    t6.tool_execution_ids = vec![tool6.id.clone()];
    t6.trigger = Some(TurnTriggerSummary::from_message(&m6));
    t6.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: chrono::Utc::now(),
        duration_ms: 15,
    });
    messages.push(m6);
    tools.push(tool6);
    turns.push(t6);

    // Turn 7: Unresolved failed turn (no later replay/recovery) — must NOT fold.
    let mut m7 = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "deployment hook failed".into(),
        },
    );
    m7.turn_id = Some("turn-7".into());
    let mut t7 = TurnRecord::new("default", "turn-7", 7);
    t7.input_message_ids = vec![m7.id.clone()];
    t7.trigger = Some(TurnTriggerSummary::from_message(&m7));
    t7.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::ProviderFailedNeedsRecovery,
        reason: Some("unresolved failure".into()),
        no_brief_reason: Some(TurnNoBriefReason::Interrupted),
        completed_at: chrono::Utc::now(),
        duration_ms: 10,
    });
    messages.push(m7);
    turns.push(t7);

    // Turn 8: Continuity turn (latest previous turn) — never folded even if SystemTick.
    let mut m8 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "latest continuity tick".into(),
        },
    );
    m8.turn_id = Some("turn-8".into());
    m8.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let mut t8 = TurnRecord::new("default", "turn-8", 8);
    t8.input_message_ids = vec![m8.id.clone()];
    t8.trigger = Some(TurnTriggerSummary::from_message(&m8));
    turns.push(t8);
    messages.push(m8);

    let current = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "What happened so far?".into(),
        },
    );

    let rendered = render_recent_turns_with_budget_from_snapshot(
        &OwnedByMessageTurnId,
        &turns,
        &messages,
        &briefs,
        &tools,
        &[] as &[TranscriptEntry],
        &current,
        None,
        64_000,
    )
    .expect("recent turns should render");

    assert!(
        rendered.contains("- Folded runtime turns [2..4]: 3 routine ticks/waits/retries omitted"),
        "expected turns 2..4 to fold into one line:\n{rendered}"
    );
    assert!(!rendered.contains("turn_id: turn-2"), "{rendered}");
    assert!(!rendered.contains("turn_id: turn-3"), "{rendered}");
    assert!(!rendered.contains("turn_id: turn-4"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-1"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-5"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-6"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-7"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-8"), "{rendered}");
}

#[test]
fn non_round_associated_brief_renders_tier_bounded_summary_with_brief_ref() {
    let turn_id = "turn-fallback-summary";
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
            text: "Check task result".into(),
        },
    );
    operator.turn_id = Some(turn_id.into());

    let assistant_entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "turn_id": turn_id,
            "blocks": [{"type": "text", "text": "Checking task status."}]
        }),
    );

    let body = format!(
        "START_MARKER {} MID_MARKER {} END_MARKER",
        "a".repeat(300),
        "b".repeat(700)
    );
    let mut fallback_brief = BriefRecord::new(
        "default",
        BriefKind::Failure,
        body,
        Some(operator.id.clone()),
        None,
    );
    fallback_brief.id = "brief-unlinked-failure".into();
    fallback_brief.turn_id = Some(turn_id.into());

    let mut ack_brief = BriefRecord::new(
        "default",
        BriefKind::Ack,
        "Queued work: ignored ack",
        Some(operator.id.clone()),
        None,
    );
    ack_brief.id = "brief-ack".into();
    ack_brief.turn_id = Some(turn_id.into());

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.input_message_ids = vec![operator.id.clone()];
    turn.produced_brief_ids = vec![fallback_brief.id.clone(), ack_brief.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&operator));

    let render_for = |mode| {
        render_turn_record_projection_with_transcript_from_snapshot(
            &CapturedTurn {
                owned_message_ids: &[operator.id.as_str()],
                trigger_summary_valid: true,
            },
            &turn,
            std::slice::from_ref(&operator),
            &[fallback_brief.clone(), ack_brief.clone()],
            &[] as &[ToolContextProjection],
            std::slice::from_ref(&assistant_entry),
            None,
            mode,
            20_000,
        )
        .unwrap()
    };

    let continuity = render_for(RecentTurnProjectionMode::Continuity);
    assert!(continuity.contains("START_MARKER"), "{continuity}");
    assert!(continuity.contains("MID_MARKER"), "{continuity}");
    assert!(continuity.contains("END_MARKER"), "{continuity}");
    assert!(
        continuity.contains("brief_ref=brief:brief-unlinked-failure"),
        "{continuity}"
    );
    assert!(!continuity.contains("brief-ack"), "{continuity}");

    let nearby = render_for(RecentTurnProjectionMode::Nearby);
    assert!(nearby.contains("START_MARKER"), "{nearby}");
    assert!(nearby.contains("MID_MARKER"), "{nearby}");
    assert!(!nearby.contains("END_MARKER"), "{nearby}");
    assert!(
        nearby.contains("brief_ref=brief:brief-unlinked-failure"),
        "{nearby}"
    );

    let older = render_for(RecentTurnProjectionMode::Older);
    assert!(older.contains("START_MARKER"), "{older}");
    assert!(!older.contains("MID_MARKER"), "{older}");
    assert!(
        older.contains("brief_ref=brief:brief-unlinked-failure"),
        "{older}"
    );
}

#[test]
fn continuity_final_reply_preserves_up_to_4800_chars_while_respecting_budget() {
    let turn_id = "turn-continuity-4800";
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
            text: "Provide the full implementation summary".into(),
        },
    );
    operator.turn_id = Some(turn_id.into());

    let intermediate_tail = "INTERMEDIATE_TRUNCATED_TAIL";
    let intermediate_round = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "turn_id": turn_id,
            "blocks": [{"type": "text", "text": format!("{} {intermediate_tail}", "x".repeat(1500))}]
        }),
    );

    let preserved_marker = "PRESERVED_AT_3600_CHARS";
    let capped_marker = "CAPPED_BEYOND_4800_CHARS";
    let final_round = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(2),
        None,
        json!({
            "turn_id": turn_id,
            "blocks": [{
                "type": "text",
                "text": format!("{} {preserved_marker} {} {capped_marker}", "y".repeat(3600), "z".repeat(1400))
            }]
        }),
    );

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.input_message_ids = vec![operator.id.clone()];
    turn.trigger = Some(TurnTriggerSummary::from_message(&operator));

    let rendered = render_recent_turns_with_budget_from_snapshot(
        &CapturedTurn {
            owned_message_ids: &[operator.id.as_str()],
            trigger_summary_valid: true,
        },
        std::slice::from_ref(&turn),
        std::slice::from_ref(&operator),
        &[] as &[BriefRecord],
        &[] as &[ToolContextProjection],
        &[intermediate_round.clone(), final_round.clone()],
        &operator,
        None,
        16_000,
    )
    .expect("continuity turn should render");

    assert!(
        !rendered.contains(intermediate_tail),
        "intermediate round remains capped at 1,200 chars"
    );
    assert!(
        rendered.contains(preserved_marker),
        "final reply must preserve content beyond 1,200 chars up to 4,800 chars"
    );
    assert!(
        !rendered.contains(capped_marker),
        "final reply must still be capped at 4,800 chars"
    );

    // Tight recent_turns budget still bounds the rendered continuity turn.
    let tight = render_recent_turns_with_budget_from_snapshot(
        &CapturedTurn {
            owned_message_ids: &[operator.id.as_str()],
            trigger_summary_valid: true,
        },
        std::slice::from_ref(&turn),
        std::slice::from_ref(&operator),
        &[] as &[BriefRecord],
        &[] as &[ToolContextProjection],
        &[intermediate_round, final_round],
        &operator,
        None,
        128,
    )
    .expect("tight budget should still render truncated continuity turn");
    assert!(
        tight.contains("[truncated recent turn; use visible refs for full evidence]"),
        "tight budget must bound Continuity output:\n{tight}"
    );
}

#[test]
fn unresolved_failed_system_tick_and_failed_readonly_tool_are_never_folded() {
    let mut messages = Vec::new();
    let mut tools = Vec::new();
    let mut turns = Vec::new();

    // Turn 1: unresolved failed SystemTick with no delivered brief.
    let mut m1 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "failed recheck".into(),
        },
    );
    m1.turn_id = Some("turn-failed-tick".into());
    m1.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let mut t1 = TurnRecord::new("default", "turn-failed-tick", 1);
    t1.input_message_ids = vec![m1.id.clone()];
    t1.trigger = Some(TurnTriggerSummary::from_message(&m1));
    t1.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Aborted,
        reason: Some("early abort before brief".into()),
        no_brief_reason: Some(TurnNoBriefReason::Aborted),
        completed_at: chrono::Utc::now(),
        duration_ms: 5,
    });
    messages.push(m1);
    turns.push(t1);

    // Turn 2: completed SystemTick whose read-only WebFetch tool failed.
    let mut m2 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "recheck with failed fetch".into(),
        },
    );
    m2.turn_id = Some("turn-failed-readonly-tool".into());
    m2.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let mut failed_fetch = fixture_tool(
        "tool-failed-fetch",
        "turn-failed-readonly-tool",
        "WebFetch",
        "HTTP 502 upstream error",
    );
    failed_fetch.status = ToolExecutionStatus::Error;
    let mut t2 = TurnRecord::new("default", "turn-failed-readonly-tool", 2);
    t2.input_message_ids = vec![m2.id.clone()];
    t2.tool_execution_ids = vec![failed_fetch.id.clone()];
    t2.trigger = Some(TurnTriggerSummary::from_message(&m2));
    t2.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: Some(TurnNoBriefReason::ToolOnlyWait),
        completed_at: chrono::Utc::now(),
        duration_ms: 10,
    });
    messages.push(m2);
    tools.push(failed_fetch);
    turns.push(t2);

    // Turn 3: Continuity turn so Turns 1 & 2 are in Nearby.
    let mut m3 = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "What failed?".into(),
        },
    );
    m3.turn_id = Some("turn-latest".into());
    let mut t3 = TurnRecord::new("default", "turn-latest", 3);
    t3.input_message_ids = vec![m3.id.clone()];
    t3.trigger = Some(TurnTriggerSummary::from_message(&m3));
    messages.push(m3);
    turns.push(t3);

    let current = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Inspect failures".into(),
        },
    );

    let rendered = render_recent_turns_with_budget_from_snapshot(
        &OwnedByMessageTurnId,
        &turns,
        &messages,
        &[] as &[BriefRecord],
        &tools,
        &[] as &[TranscriptEntry],
        &current,
        None,
        64_000,
    )
    .expect("recent turns should render");

    assert!(!rendered.contains("Folded runtime turns"), "{rendered}");
    assert!(rendered.contains("turn_id: turn-failed-tick"), "{rendered}");
    assert!(
        rendered.contains("turn_id: turn-failed-readonly-tool"),
        "{rendered}"
    );
    assert!(rendered.contains("HTTP 502 upstream error"), "{rendered}");
}

#[test]
fn folded_runs_split_around_separately_rendered_continuation_turn() {
    let mut messages = Vec::new();
    let mut turns = Vec::new();

    // Turn 2: foldable SystemTick before the operator continuation turn.
    let mut m2 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "tick before operator".into(),
        },
    );
    m2.turn_id = Some("turn-tick-before".into());
    m2.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let mut t2 = TurnRecord::new("default", "turn-tick-before", 2);
    t2.input_message_ids = vec![m2.id.clone()];
    t2.trigger = Some(TurnTriggerSummary::from_message(&m2));
    messages.push(m2);
    turns.push(t2);

    // Turn 3: latest trusted operator turn (continuation_turn_id, rendered at end).
    let mut m3 = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Run full checks and report back".into(),
        },
    );
    m3.turn_id = Some("turn-operator-anchor".into());
    m3.message_seq = Some(3);
    let mut t3 = TurnRecord::new("default", "turn-operator-anchor", 3);
    t3.input_message_ids = vec![m3.id.clone()];
    t3.trigger = Some(TurnTriggerSummary::from_message(&m3));
    messages.push(m3);
    turns.push(t3);

    // Turn 4: foldable SystemTick after the operator continuation turn.
    let mut m4 = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_item_recheck".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "tick after operator".into(),
        },
    );
    m4.turn_id = Some("turn-tick-after".into());
    m4.trigger_kind = Some(ContinuationTriggerKind::SystemTick);
    let mut t4 = TurnRecord::new("default", "turn-tick-after", 4);
    t4.input_message_ids = vec![m4.id.clone()];
    t4.trigger = Some(TurnTriggerSummary::from_message(&m4));
    messages.push(m4);
    turns.push(t4);

    // Current input is a task-result continuation (so Turn 3 is rendered separately at end).
    let current = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "cargo test finished".into(),
        },
    );

    let rendered = render_recent_turns_with_budget_from_snapshot(
        &OwnedByMessageTurnId,
        &turns,
        &messages,
        &[] as &[BriefRecord],
        &[] as &[ToolContextProjection],
        &[] as &[TranscriptEntry],
        &current,
        None,
        64_000,
    )
    .expect("recent turns should render");

    assert!(
        rendered.contains("- Folded runtime turns [2..2]: 1 routine ticks/waits/retries omitted"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- Folded runtime turns [4..4]: 1 routine ticks/waits/retries omitted"),
        "{rendered}"
    );
    assert!(!rendered.contains("[2..4]"), "{rendered}");
    assert!(
        rendered.contains("turn_id: turn-operator-anchor"),
        "{rendered}"
    );
}
