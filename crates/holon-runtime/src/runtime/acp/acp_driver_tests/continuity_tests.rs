use super::*;

fn execution_with_root_id(
    root: &std::path::Path,
    execution_root_id: Option<&str>,
    writable: bool,
) -> EffectiveExecution {
    let access = if writable {
        crate::system::WorkspaceAccessMode::ExclusiveWrite
    } else {
        crate::system::WorkspaceAccessMode::SharedRead
    };
    let view = crate::system::WorkspaceView::new(
        Some("agent_home:default".into()),
        root.to_path_buf(),
        root.to_path_buf(),
        root.to_path_buf(),
        execution_root_id.map(str::to_owned),
        Some(access),
        crate::system::WorkspaceProjectionKind::CanonicalRoot,
        None,
    )
    .expect("workspace view");
    EffectiveExecution {
        profile: crate::system::ExecutionProfile::default(),
        workspace: view,
        scope: crate::system::ExecutionScopeKind::AgentTurn,
        attached_workspaces: Vec::new(),
    }
}

fn rotation_audit_reasons(runtime: &RuntimeHandle) -> Vec<(String, String)> {
    let connection = runtime.runtime_db().connection().unwrap();
    let mut stmt = connection
        .prepare(
            "SELECT data_json FROM audit_events
             WHERE kind = 'acp_session_rotated'
             ORDER BY event_seq ASC",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| {
            let payload: Value = serde_json::from_str(&row.unwrap()).unwrap();
            let data = &payload["data"];
            (
                data["previous_session_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                data["reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    rows
}

#[tokio::test]
async fn persisted_raw_path_resumes_when_restart_synthesizes_canonical_root_id() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let pre_restart = execution_with_root_id(root.path(), None, true);
    let post_restart =
        execution_with_root_id(root.path(), Some("canonical_root:agent_home:default"), true);

    turn(&runtime, &pre_restart, "before restart").await;
    let first = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state persisted");
    assert_eq!(
        first.bound_execution_root,
        root.path().to_string_lossy().as_ref()
    );

    // Attach a session grant so we verify grants survive the raw-path -> canonical_root upgrade.
    runtime
        .persist_acp_session_grants(
            &first.resume_session_id,
            vec![crate::types::AcpSessionGrant {
                tool_kind: Some("read".into()),
                path_scope: Some(root.path().to_string_lossy().into_owned()),
                trust_domain: root.path().to_string_lossy().into_owned(),
            }],
        )
        .await
        .unwrap();

    // Simulate daemon restart by retiring the in-memory resident process and installing a fresh peer.
    runtime.retire_acp_session("daemon-restart").await;
    let resumed_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    turn(&runtime, &post_restart, "after restart").await;

    assert_eq!(peer.method_count("session/new"), 1);
    assert_eq!(resumed_peer.method_count("session/resume"), 1);
    assert_eq!(resumed_peer.method_count("session/new"), 0);
    assert_eq!(
        resumed_peer.resumed_sessions(),
        vec![first.resume_session_id.clone()]
    );
    assert!(
        rotation_audit_reasons(&runtime).is_empty(),
        "canonicalizing the same physical root must not emit acp_session_rotated"
    );

    let after = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state still persisted");
    assert_eq!(after.resume_session_id, first.resume_session_id);
    assert_eq!(
        after.bound_execution_root,
        "canonical_root:agent_home:default"
    );
    assert_eq!(after.session_grants.len(), 1);

    let prompt = resumed_peer.prompts().pop().expect("prompt sent").1;
    assert!(
        !prompt.contains("ACP session rotated"),
        "resumed session must not receive a rotation notice: {prompt}"
    );
    assert!(prompt.contains("after restart"));
}

#[tokio::test]
async fn real_binding_mismatch_audits_rotation_and_injects_history_hint_without_summary() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let _peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root_a = tempdir().unwrap();
    let root_b = tempdir().unwrap();

    turn(
        &runtime,
        &execution_with_root_id(root_a.path(), Some("canonical_root:ws_a"), true),
        "turn on root a",
    )
    .await;
    let first = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state persisted");

    runtime.retire_acp_session("switch-workspace").await;
    let rotated_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    turn(
        &runtime,
        &execution_with_root_id(root_b.path(), Some("canonical_root:ws_b"), true),
        "turn on root b",
    )
    .await;

    assert_eq!(rotated_peer.method_count("session/resume"), 0);
    assert_eq!(rotated_peer.method_count("session/new"), 1);
    assert_eq!(
        rotation_audit_reasons(&runtime),
        vec![(first.resume_session_id.clone(), "binding_mismatch".into())]
    );

    let prompt = rotated_peer.prompts().pop().expect("prompt sent").1;
    assert!(
        prompt.contains(&first.resume_session_id),
        "rotation notice must name the previous session: {prompt}"
    );
    assert!(
        prompt.contains("binding_mismatch"),
        "rotation notice must include the rotation reason: {prompt}"
    );
    assert!(
        prompt.contains("holon transcript --limit 20"),
        "rotation notice must tell the new session how to inspect history: {prompt}"
    );
    assert!(prompt.contains("turn on root b"));
}

#[tokio::test]
async fn durable_brief_fallback_supplies_summary_when_last_turn_terminal_is_none() {
    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let _peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);

    turn(&runtime, &exec, "first turn").await;
    let first = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session state persisted");

    // Persist a completed brief while leaving `state.last_turn_terminal = None`,
    // matching what happens after a mid-turn crash where `last_turn_terminal` was cleared.
    let prior_message = crate::types::MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        crate::types::MessageBody::Text {
            text: "first turn".into(),
        },
    );
    let mut prior_brief =
        crate::brief::make_result("default", &prior_message, "durable prior assistant answer");
    prior_brief.related_message_id = None;
    prior_brief.turn_id = Some("turn_durable_prior".into());
    prior_brief.turn_index = Some(1);
    runtime.persist_brief(&prior_brief).await.unwrap();
    runtime
        .update_agent_state(|state| {
            state.last_turn_terminal = None;
            Ok(())
        })
        .await
        .unwrap();

    runtime.retire_acp_session("restart").await;
    let rotated_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: true,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    turn(&runtime, &exec, "second turn after crash").await;

    let prompt = rotated_peer.prompts().pop().expect("prompt sent").1;
    assert!(prompt.contains(&first.resume_session_id));
    assert!(prompt.contains("resume_session_not_found"));
    assert!(prompt.contains("holon transcript --limit 20"));
    assert!(
        prompt.contains(
            "Bounded handoff from the previous ACP session:\ndurable prior assistant answer"
        ),
        "durable turn_records fallback must recover the prior summary: {prompt}"
    );
    assert!(prompt.contains("second turn after crash"));
}

#[tokio::test]
async fn interactive_turn_startup_preserves_prior_summary_across_acp_session_rotation() {
    use crate::types::{
        AdmissionContext, AgentExecutionDriver, AgentExecutionDriverKind, ControlAction,
        MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    };

    let (_home, _workspace, runtime) = acp_continuity_runtime();
    let first_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: false,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;
    runtime
        .apply_execution_driver(AgentExecutionDriver {
            kind: AgentExecutionDriverKind::Acp,
            harness_profile: Some(holon_acp::antigravity::NAME.into()),
            role: None,
        })
        .await
        .unwrap();

    let send_prompt = |text: &str| {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("control".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        )
    };

    // Run turn 1 through the full interactive dispatch pipeline.
    runtime
        .enqueue(send_prompt("propose v145 migration"))
        .await
        .unwrap();
    let runner = tokio::spawn(runtime.clone().run());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            if state.turn_index >= 1
                && state.last_turn_terminal.is_some()
                && state.status == crate::types::AgentStatus::Asleep
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("turn 1 should settle and sleep with last_turn_terminal");

    let first_session = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("turn 1 persisted ACP session");
    assert_eq!(first_peer.method_count("session/new"), 1);

    // Simulate restart where the upstream peer no longer has the previous session.
    runtime.retire_acp_session("restart").await;
    let rotated_peer = install_test_peer(
        &runtime,
        TestPeerConfig {
            supports_resume: true,
            supports_load: false,
            resume_missing: true,
            prompt_error: None,
            model_behavior: TestPeerModelBehavior::Unsupported,
        },
    )
    .await;

    // Run turn 2 through the full interactive dispatch pipeline (which clears
    // `state.last_turn_terminal` in `begin_*_turn` before calling `run_acp_turn`).
    runtime
        .enqueue(send_prompt("looks good, go ahead"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            if state.turn_index >= 2 && state.last_turn_terminal.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("turn 2 should settle after ACP rotation");
    runtime.control(ControlAction::Stop).await.unwrap();
    runner.await.unwrap().unwrap();

    assert_eq!(rotated_peer.method_count("session/resume"), 1);
    assert_eq!(rotated_peer.method_count("session/new"), 1);
    let prompt = rotated_peer.prompts().pop().expect("turn 2 prompt sent").1;
    assert!(
        prompt.contains(&first_session.resume_session_id),
        "turn 2 must be told which ACP session rotated: {prompt}"
    );
    assert!(
        prompt.contains("holon transcript --limit 20"),
        "turn 2 must be told how to inspect prior history: {prompt}"
    );
    assert!(
        prompt.contains("Bounded handoff from the previous ACP session:\nround 1"),
        "turn 2 must still receive turn 1's assistant summary despite turn-start reset: {prompt}"
    );
    assert!(prompt.contains("looks good, go ahead"));
}
