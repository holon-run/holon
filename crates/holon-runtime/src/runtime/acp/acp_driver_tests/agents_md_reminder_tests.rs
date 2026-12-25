use super::*;
use crate::runtime::agent_message_delivery::MaterializedPromptAttachment;
use crate::types::{
    AgentsMdKind, AgentsMdLoadStatus, AgentsMdScope, AgentsMdSource, LoadedAgentsMd,
    AGENTS_MD_FILE_SOFT_LIMIT_CHARS, AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS,
};

fn reminder_block_positions(blocks: &[Value]) -> Vec<usize> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(idx, block)| {
            (block.get("type").and_then(Value::as_str) == Some("text")
                && block.get("text").and_then(Value::as_str)
                    == Some(ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER))
            .then_some(idx)
        })
        .collect()
}

fn write_agent_home_agents_md(runtime: &RuntimeHandle, content: &str) {
    std::fs::write(runtime.agent_home().join("AGENTS.md"), content).unwrap();
}

fn synthetic_agents_md_source(scope: AgentsMdScope, path: &str, content: String) -> AgentsMdSource {
    AgentsMdSource {
        scope,
        kind: AgentsMdKind::AgentsMd,
        path: std::path::PathBuf::from(path),
        total_chars: content.chars().count(),
        content,
        truncated: false,
    }
}

fn assert_no_reminder_in_non_prompt_requests(peer: &TestPeerLog) {
    for (method, params) in peer.requests() {
        if method == "session/prompt" {
            continue;
        }
        let serialized = serde_json::to_string(&params).unwrap();
        assert!(
            !serialized.contains(ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER)
                && !serialized.contains("Holon maintenance notice"),
            "reminder must never appear in `{method}`: {serialized}"
        );
    }
}

#[test]
fn synthetic_agent_home_budget_reminder_thresholds_and_consumption_rules() {
    let home = tempdir().unwrap();
    let caps = holon_acp::protocol::PromptCapabilities::default();
    let mut gate = AcpAgentHomeBudgetReminder::default();

    // Unknown (None or absent status) skips and does not consume.
    assert!(!gate.should_attach(None));
    assert!(!gate.is_consumed());
    let not_found = LoadedAgentsMd {
        agent_status: AgentsMdLoadStatus::NotFound,
        ..LoadedAgentsMd::default()
    };
    assert!(!gate.should_attach(Some(&not_found)));
    assert!(!gate.is_consumed());

    // 15,999 and 16,000 chars (ASCII and multi-byte) do not trigger or consume.
    for ch in ['a', '中', '🚀'] {
        for count in [
            AGENTS_MD_FILE_SOFT_LIMIT_CHARS - 1,
            AGENTS_MD_FILE_SOFT_LIMIT_CHARS,
        ] {
            let loaded = LoadedAgentsMd {
                agent_source: Some(synthetic_agents_md_source(
                    AgentsMdScope::Agent,
                    "/agent/AGENTS.md",
                    ch.to_string().repeat(count),
                )),
                agent_status: AgentsMdLoadStatus::Loaded,
                ..LoadedAgentsMd::default()
            };
            assert!(
                !gate.should_attach(Some(&loaded)),
                "char={ch:?} count={count} must not trigger"
            );
            assert!(!gate.is_consumed());
        }
    }

    // Only user_global or workspace over 16,000, or combined > 32,000 with Home <= 16,000,
    // must never trigger or consume.
    let other_layers_over = LoadedAgentsMd {
        user_global_source: Some(synthetic_agents_md_source(
            AgentsMdScope::UserGlobal,
            "/user/.agents/AGENTS.md",
            "g".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 5_000),
        )),
        user_global_status: AgentsMdLoadStatus::Loaded,
        agent_source: Some(synthetic_agents_md_source(
            AgentsMdScope::Agent,
            "/agent/AGENTS.md",
            "中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS),
        )),
        agent_status: AgentsMdLoadStatus::Loaded,
        workspace_source: Some(synthetic_agents_md_source(
            AgentsMdScope::Workspace,
            "/repo/AGENTS.md",
            "w".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 5_000),
        )),
        workspace_status: AgentsMdLoadStatus::Loaded,
    };
    assert!(other_layers_over.total_chars() > AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS);
    assert!(!gate.should_attach(Some(&other_layers_over)));
    assert!(!gate.is_consumed());

    // After unknown/under-budget checks, 16,001 chars (multi-byte) triggers.
    let over_16001 = LoadedAgentsMd {
        agent_source: Some(synthetic_agents_md_source(
            AgentsMdScope::Agent,
            "/agent/AGENTS.md",
            "中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1),
        )),
        agent_status: AgentsMdLoadStatus::Loaded,
        ..LoadedAgentsMd::default()
    };
    assert!(gate.should_attach(Some(&over_16001)));

    // Merely building prompt blocks without sending does not consume the gate.
    let blocks = build_acp_prompt_blocks(
        home.path(),
        "do work".into(),
        &[],
        &caps,
        ACP_INLINE_IMAGE_MAX_BYTES,
        ACP_INLINE_IMAGE_TOTAL_MAX_BYTES,
        true,
    );
    assert_eq!(blocks.len(), 2);
    assert!(matches!(&blocks[0], ContentBlock::Text { text } if text == "do work"));
    assert!(
        matches!(&blocks[1], ContentBlock::Text { text } if text == ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER)
    );
    assert!(
        !gate.is_consumed() && gate.should_attach(Some(&over_16001)),
        "constructing prompt blocks without sending must not consume the session opportunity"
    );

    // Once marked sent (at actual dispatch), further growth / fingerprint change /
    // drop-and-re-cross / subsequent send on the same resident session never re-trigger.
    gate.mark_sent();
    assert!(gate.is_consumed());
    assert!(!gate.should_attach(Some(&over_16001)));
    let grown = LoadedAgentsMd {
        agent_source: Some(synthetic_agents_md_source(
            AgentsMdScope::Agent,
            "/agent/AGENTS.md",
            "x".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 5_000),
        )),
        agent_status: AgentsMdLoadStatus::Loaded,
        ..LoadedAgentsMd::default()
    };
    assert!(!gate.should_attach(Some(&grown)));
    let dropped = LoadedAgentsMd {
        agent_source: Some(synthetic_agents_md_source(
            AgentsMdScope::Agent,
            "/agent/AGENTS.md",
            "short".into(),
        )),
        agent_status: AgentsMdLoadStatus::Loaded,
        ..LoadedAgentsMd::default()
    };
    assert!(!gate.should_attach(Some(&dropped)));
    assert!(!gate.should_attach(Some(&over_16001)));
}

#[tokio::test]
async fn first_turn_over_budget_sends_once_across_growth_re_cross_and_matches_baseline_calls() {
    // Baseline: exact 16,000 multi-byte chars (48,000 bytes) across 5 turns -> 0 reminders.
    let (_base_home, base_workspace, base_runtime) = acp_continuity_runtime();
    write_agent_home_agents_md(&base_runtime, &"中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS));
    let base_peer = install_test_peer(
        &base_runtime,
        TestPeerConfig {
            supports_resume: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let base_exec = execution(base_workspace.path(), true);
    for prompt in ["t1", "t2", "t3", "t4", "t5"] {
        turn(&base_runtime, &base_exec, prompt).await;
    }
    assert_eq!(base_peer.handshakes(), 1);
    assert_eq!(base_peer.method_count("session/prompt"), 5);
    for (idx, blocks) in base_peer.prompt_blocks().iter().enumerate() {
        assert!(
            reminder_block_positions(blocks).is_empty(),
            "baseline turn {idx} at 16,000 chars must not emit reminder: {blocks:?}"
        );
    }

    // Over-budget from turn 1, then unchanged, grown/changed fingerprint, dropped below
    // budget, and crossed again in the same resident session.
    let (_home, workspace, runtime) = acp_continuity_runtime();
    write_agent_home_agents_md(&runtime, &"中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1));
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let exec = execution(workspace.path(), true);

    turn(&runtime, &exec, "t1").await;
    // Grow + change fingerprint on turn 2 & 3.
    write_agent_home_agents_md(&runtime, &"a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 500));
    turn(&runtime, &exec, "t2").await;
    write_agent_home_agents_md(&runtime, &"b".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 500));
    turn(&runtime, &exec, "t3").await;
    // Drop below threshold on turn 4, then re-cross on turn 5.
    write_agent_home_agents_md(&runtime, "compact");
    turn(&runtime, &exec, "t4").await;
    write_agent_home_agents_md(
        &runtime,
        &"c".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1_000),
    );
    turn(&runtime, &exec, "t5").await;

    // Exact same RPC call sequence and counts as baseline: no extra wake/prompt/rotation.
    assert_eq!(peer.handshakes(), 1);
    assert_eq!(peer.methods(), base_peer.methods());
    assert_eq!(peer.method_count("session/prompt"), 5);
    assert_no_reminder_in_non_prompt_requests(&peer);

    let all_blocks = peer.prompt_blocks();
    assert_eq!(all_blocks.len(), 5);
    assert_eq!(
        reminder_block_positions(&all_blocks[0]),
        vec![1],
        "turn 1 must attach reminder as independent trailing text block: {:?}",
        all_blocks[0]
    );
    assert_eq!(all_blocks[0].len(), 2);
    assert_eq!(all_blocks[0][0]["text"], "t1");
    for (idx, blocks) in all_blocks.iter().enumerate().skip(1) {
        assert!(
            reminder_block_positions(blocks).is_empty(),
            "turn {} in same resident session must not re-send reminder: {blocks:?}",
            idx + 1
        );
        assert_eq!(blocks.len(), 1);
    }
}

fn set_test_user_home(runtime: &RuntimeHandle, user_home: &std::path::Path) {
    let mut snapshot = (**runtime.inner.config_snapshot.load()).clone();
    snapshot.user_home_dir = Some(user_home.to_path_buf());
    runtime.inner.config_snapshot.store(Arc::new(snapshot));
}

#[tokio::test]
async fn mid_session_unknown_then_crossing_and_other_layers_only_never_trigger() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let user_home = tempdir().unwrap();
    set_test_user_home(&runtime, user_home.path());
    // Put oversized AGENTS.md in workspace and user_global; keep agent_home absent first.
    std::fs::write(
        workspace.path().join("AGENTS.md"),
        "w".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 4_000),
    )
    .unwrap();
    let user_agents_dir = user_home.path().join(".agents");
    std::fs::create_dir_all(&user_agents_dir).unwrap();
    std::fs::write(
        user_agents_dir.join("AGENTS.md"),
        "u".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 4_000),
    )
    .unwrap();

    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let exec = execution(workspace.path(), true);

    // Turn 1: agent_home/AGENTS.md absent -> unknown, no reminder, does not consume.
    turn(&runtime, &exec, "turn-1-missing").await;

    // Turn 2: unreadable invalid UTF-8 bytes -> unknown, turn succeeds, does not consume.
    std::fs::write(
        runtime.agent_home().join("AGENTS.md"),
        [0xff_u8, 0xfe, 0xfd],
    )
    .unwrap();
    turn(&runtime, &exec, "turn-2-invalid-utf8").await;

    // Turn 3: exact 16,000 multi-byte chars (48,000 bytes; combined with workspace > 32,000)
    // -> still not strictly over Home budget, does not consume.
    write_agent_home_agents_md(&runtime, &"中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS));
    turn(&runtime, &exec, "turn-3-exact-16000").await;

    // Turn 4: crosses to 16,001 chars mid-session -> triggers on turn 4 in same resident session.
    write_agent_home_agents_md(&runtime, &"中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1));
    turn(&runtime, &exec, "turn-4-crosses").await;

    // Turn 5: still over budget -> already consumed, no second reminder.
    write_agent_home_agents_md(
        &runtime,
        &"中".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 200),
    );
    turn(&runtime, &exec, "turn-5-already-sent").await;

    assert_eq!(peer.handshakes(), 1);
    assert_eq!(peer.method_count("session/prompt"), 5);
    assert_no_reminder_in_non_prompt_requests(&peer);

    let all_blocks = peer.prompt_blocks();
    assert_eq!(all_blocks.len(), 5);
    assert!(reminder_block_positions(&all_blocks[0]).is_empty());
    assert!(reminder_block_positions(&all_blocks[1]).is_empty());
    assert!(reminder_block_positions(&all_blocks[2]).is_empty());
    assert_eq!(reminder_block_positions(&all_blocks[3]), vec![1]);
    assert_eq!(all_blocks[3][0]["text"], "turn-4-crosses");
    assert!(reminder_block_positions(&all_blocks[4]).is_empty());
}

#[tokio::test]
async fn prepare_failure_before_send_preserves_opportunity_and_prompt_failure_does_not_retry() {
    // Part A: model-selection failure before session/prompt is sent stores the resident
    // session back without consuming the reminder opportunity.
    let (_home_a, workspace_a, runtime_a) = acp_continuity_runtime();
    write_agent_home_agents_md(&runtime_a, &"a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1));
    let peer_a = install_test_peer(
        &runtime_a,
        TestPeerConfig {
            supports_resume: true,
            model_behavior: TestPeerModelBehavior::Modern,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let exec_a = execution(workspace_a.path(), true);
    let meta = acp_turn_metadata();

    let set_model_config = |model: Option<&str>| {
        let mut config = crate::config::AcpConfigFile::default();
        config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                model: model.map(str::to_owned),
                ..Default::default()
            },
        );
        runtime_a.set_acp_config_for_test(config);
    };

    set_model_config(Some("mismatch-model"));
    let prep_err = runtime_a
        .run_acp_turn(
            "default",
            "blocked-before-send",
            &[],
            &exec_a,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await;
    assert!(
        prep_err.is_err(),
        "mismatched model selection must fail before session/prompt"
    );
    assert_eq!(peer_a.handshakes(), 1);
    assert_eq!(peer_a.method_count("session/prompt"), 0);

    // Clear model override and send on the SAME resident session: reminder must still fire!
    set_model_config(None);
    turn(&runtime_a, &exec_a, "first-real-send").await;
    assert_eq!(
        peer_a.handshakes(),
        1,
        "must reuse the exact same resident session"
    );
    assert_eq!(peer_a.method_count("session/prompt"), 1);
    assert_eq!(
        reminder_block_positions(&peer_a.prompt_blocks()[0]),
        vec![1]
    );

    // Part B: actual session/prompt send failure sends once with reminder, does NOT retry
    // in that resident session, and rebuilding on the next turn may remind once again.
    let (_home_b, workspace_b, runtime_b) = acp_continuity_runtime();
    write_agent_home_agents_md(&runtime_b, &"a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1));
    let failing_peer = install_test_peer(
        &runtime_b,
        TestPeerConfig {
            supports_resume: true,
            prompt_error: Some(holon_acp::RpcError::new(-32099, "transient peer failure")),
            ..TestPeerConfig::default()
        },
    )
    .await;
    let exec_b = execution(workspace_b.path(), true);
    let send_err = runtime_b
        .run_acp_turn(
            "default",
            "fails-on-send",
            &[],
            &exec_b,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await;
    assert!(
        send_err.is_err(),
        "peer error must surface from run_acp_turn"
    );
    assert_eq!(
        failing_peer.method_count("session/prompt"),
        1,
        "failed session/prompt must not retry within the resident session"
    );
    assert_eq!(
        reminder_block_positions(&failing_peer.prompt_blocks()[0]),
        vec![1],
        "the single failed request carried the reminder block"
    );
    assert_no_reminder_in_non_prompt_requests(&failing_peer);

    // Next turn after failure rebuilds the resident session (resume) and reminds once.
    let recovered_peer = install_test_peer(
        &runtime_b,
        TestPeerConfig {
            supports_resume: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    turn(&runtime_b, &exec_b, "after-failure-rebuild").await;
    turn(&runtime_b, &exec_b, "after-failure-second").await;
    assert_eq!(recovered_peer.handshakes(), 1);
    assert_eq!(recovered_peer.resumed_sessions().len(), 1);
    assert_eq!(recovered_peer.method_count("session/prompt"), 2);
    assert_eq!(
        reminder_block_positions(&recovered_peer.prompt_blocks()[0]),
        vec![1]
    );
    assert!(reminder_block_positions(&recovered_peer.prompt_blocks()[1]).is_empty());
    assert_no_reminder_in_non_prompt_requests(&recovered_peer);
}

#[tokio::test]
async fn rebuild_recovery_and_rotation_may_remind_once_without_polluting_control_or_handoff() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    write_agent_home_agents_md(&runtime, &"a".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 1));
    let exec = execution(workspace.path(), true);

    // 1. Initial resident session: remind on turn 1 only.
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    turn(&runtime, &exec, "initial-1").await;
    turn(&runtime, &exec, "initial-2").await;
    assert_eq!(peer.handshakes(), 1);
    assert_eq!(peer.method_count("session/prompt"), 2);
    assert_eq!(reminder_block_positions(&peer.prompt_blocks()[0]), vec![1]);
    assert!(reminder_block_positions(&peer.prompt_blocks()[1]).is_empty());

    // 2. Retire resident session and recover via session/resume (same logical session ID).
    runtime.retire_acp_session("test_idle_retirement").await;
    turn(&runtime, &exec, "resumed-1").await;
    turn(&runtime, &exec, "resumed-2").await;
    assert_eq!(peer.handshakes(), 2);
    assert_eq!(peer.resumed_sessions().len(), 1);
    assert_eq!(peer.method_count("session/prompt"), 4);
    assert_eq!(
        reminder_block_positions(&peer.prompt_blocks()[2]),
        vec![1],
        "rebuilt resident session after resume may remind once again"
    );
    assert!(reminder_block_positions(&peer.prompt_blocks()[3]).is_empty());
    assert_no_reminder_in_non_prompt_requests(&peer);

    // 3. Retire and force session rotation (-32002 -> session/new + recovery handoff summary).
    runtime.retire_acp_session("test_rotation").await;
    let rotated_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            resume_missing: true,
            ..TestPeerConfig::default()
        },
    )
    .await;
    let meta = acp_turn_metadata().with_prior_recovery_summary(Some("PRIOR_RECOVERY_FACT".into()));
    runtime
        .run_acp_turn(
            "default",
            "rotated-1",
            &[],
            &exec,
            &antigravity_binding(),
            &meta,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    turn(&runtime, &exec, "rotated-2").await;

    assert_eq!(rotated_peer.handshakes(), 1);
    assert_eq!(rotated_peer.resumed_sessions().len(), 1);
    assert_eq!(rotated_peer.new_sessions().len(), 1);
    assert_eq!(rotated_peer.method_count("session/prompt"), 2);
    assert_no_reminder_in_non_prompt_requests(&rotated_peer);

    let rotated_first_blocks = &rotated_peer.prompt_blocks()[0];
    let handoff_text = rotated_first_blocks[0]["text"].as_str().unwrap();
    assert!(
        handoff_text.contains("ACP session rotated")
            && handoff_text.contains("PRIOR_RECOVERY_FACT"),
        "recovery handoff must remain intact in blocks[0]: {handoff_text}"
    );
    assert!(
        !handoff_text.contains(ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER)
            && !handoff_text.contains("Holon maintenance notice"),
        "reminder must never be merged into the recovery handoff summary: {handoff_text}"
    );
    assert_eq!(reminder_block_positions(rotated_first_blocks), vec![1]);
    assert!(reminder_block_positions(&rotated_peer.prompt_blocks()[1]).is_empty());
}

#[tokio::test]
async fn sentinel_non_leakage_and_preservation_of_task_attachments_role_and_recovery() {
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png";
    let setup_attachments = |runtime: &RuntimeHandle| {
        let inbox = runtime.agent_home().join("media").join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("shot.png"), png_bytes).unwrap();
        std::fs::write(inbox.join("spec.txt"), b"spec body").unwrap();
        vec![
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/shot.png".into(),
                media_type: Some("image/png".into()),
                name: Some("shot.png".into()),
            },
            MaterializedPromptAttachment {
                kind: "file".into(),
                relative_path: "media/inbox/spec.txt".into(),
                media_type: Some("text/plain".into()),
                name: Some("spec.txt".into()),
            },
        ]
    };

    // Test both §3.3 negotiated systemPrompt channel and prose-role fallback.
    for (system_prompt_cap, label) in [
        (Some(json!({"append": true})), "negotiated_system_prompt"),
        (None, "prose_role_fallback"),
    ] {
        // Under-budget baseline.
        let (_base_home, base_workspace, base_runtime) = acp_continuity_runtime();
        let base_attachments = setup_attachments(&base_runtime);
        let base_peer = install_test_peer_full(
            &base_runtime,
            TestPeerConfig {
                supports_resume: true,
                resume_missing: true,
                ..TestPeerConfig::default()
            },
            0,
            None,
            system_prompt_cap.clone(),
            true,
        )
        .await;
        // Seed a persisted session so rotation recovery summary also runs.
        base_runtime
            .persist_acp_session_state(
                "antigravity",
                "s-prev",
                &base_workspace.path().to_string_lossy(),
                &[],
                None,
                None,
            )
            .await
            .unwrap();
        let base_exec = execution(base_workspace.path(), true);
        let binding = AcpDriverBinding {
            profile: "antigravity".into(),
            role: Some("ROLE_SENTINEL_REVIEWER".into()),
        };
        let meta = AcpTurnMetadata::resolve(
            Some("turn-acp-sentinel"),
            7,
            Some(Some("wi-sentinel")),
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .unwrap()
        .with_prior_recovery_summary(Some("RECOVERY_SUMMARY_SENTINEL".into()));

        base_runtime
            .run_acp_turn(
                "default",
                "TASK_SENTINEL_BODY",
                &base_attachments,
                &base_exec,
                &binding,
                &meta,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        // Over-budget run with sentinels embedded in all three AGENTS.md layers.
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let user_home = tempdir().unwrap();
        set_test_user_home(&runtime, user_home.path());
        let attachments = setup_attachments(&runtime);
        let home_sentinel_content = format!(
            "SENTINEL_HOME_SECRET_BODY_5914\n{}",
            "h".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 50)
        );
        write_agent_home_agents_md(&runtime, &home_sentinel_content);
        std::fs::write(
            workspace.path().join("AGENTS.md"),
            format!(
                "SENTINEL_WORKSPACE_SECRET_5914\n{}",
                "w".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 50)
            ),
        )
        .unwrap();
        let dir = user_home.path().join(".agents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("AGENTS.md"),
            format!(
                "SENTINEL_GLOBAL_SECRET_5914\n{}",
                "g".repeat(AGENTS_MD_FILE_SOFT_LIMIT_CHARS + 50)
            ),
        )
        .unwrap();
        let peer = install_test_peer_full(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                resume_missing: true,
                ..TestPeerConfig::default()
            },
            0,
            None,
            system_prompt_cap,
            true,
        )
        .await;
        runtime
            .persist_acp_session_state(
                "antigravity",
                "s-prev",
                &workspace.path().to_string_lossy(),
                &[],
                None,
                None,
            )
            .await
            .unwrap();
        let exec = execution(workspace.path(), true);

        runtime
            .run_acp_turn(
                "default",
                "TASK_SENTINEL_BODY",
                &attachments,
                &exec,
                &binding,
                &meta,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        // Exact same method counts and negotiated role channel.
        assert_eq!(peer.methods(), base_peer.methods(), "{label}");
        assert_eq!(
            peer.new_session_system_prompts(),
            base_peer.new_session_system_prompts(),
            "{label}: §3.3 systemPrompt channel must remain unchanged"
        );
        assert_no_reminder_in_non_prompt_requests(&peer);

        let base_blocks = &base_peer.prompt_blocks()[0];
        let blocks = &peer.prompt_blocks()[0];
        assert_eq!(base_blocks.len(), 3, "{label}: handoff + image + file");
        assert_eq!(
            blocks.len(),
            4,
            "{label}: handoff + image + file + trailing reminder"
        );

        // Task handoff (including role fallback + recovery summary) is byte-for-byte identical.
        assert_eq!(
            blocks[0], base_blocks[0],
            "{label}: blocks[0] handoff/role/recovery must remain identical"
        );
        // Image attachment is identical; resource link preserves name & file:// URI scheme.
        assert_eq!(blocks[1], base_blocks[1], "{label}: image block preserved");
        assert_eq!(blocks[2]["type"], "resource_link", "{label}");
        assert_eq!(blocks[2]["name"], base_blocks[2]["name"], "{label}");

        // Reminder is strictly the fixed independent trailing text block.
        assert_eq!(reminder_block_positions(blocks), vec![3], "{label}");
        let reminder_text = blocks[3]["text"].as_str().unwrap();
        assert_eq!(reminder_text, ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER);

        // Sentinel & internal-info non-leakage assertions on reminder block and all wire requests.
        let agent_home_str = runtime.agent_home().to_string_lossy().into_owned();
        let workspace_str = workspace.path().to_string_lossy().into_owned();
        for forbidden in [
            "SENTINEL_HOME_SECRET_BODY_5914",
            "SENTINEL_WORKSPACE_SECRET_5914",
            "SENTINEL_GLOBAL_SECRET_5914",
            agent_home_str.as_str(),
            workspace_str.as_str(),
            "turn-acp-sentinel",
            "wi-sentinel",
            "workspace://",
            "MemorySearch",
            "MemoryGet",
            "ApplyPatch",
            "memory/operator.md",
            "memory/self.md",
            "truncated",
            "16050",
            "16,050",
        ] {
            assert!(
                !reminder_text.contains(forbidden),
                "{label}: reminder block leaked forbidden token `{forbidden}`: {reminder_text}"
            );
        }

        // Sentinels from AGENTS.md file contents must never appear anywhere in any wire request.
        let all_wire = serde_json::to_string(&peer.requests()).unwrap();
        for secret in [
            "SENTINEL_HOME_SECRET_BODY_5914",
            "SENTINEL_WORKSPACE_SECRET_5914",
            "SENTINEL_GLOBAL_SECRET_5914",
        ] {
            assert!(
                !all_wire.contains(secret),
                "{label}: wire requests leaked AGENTS.md content sentinel `{secret}`"
            );
        }
    }
}
