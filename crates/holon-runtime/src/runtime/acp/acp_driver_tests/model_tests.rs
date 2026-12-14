use super::*;

fn config(model: Option<&str>) -> crate::config::AcpConfigFile {
    let mut config = crate::config::AcpConfigFile::default();
    if let Some(model) = model {
        config.profiles.insert(
            holon_acp::antigravity::NAME.into(),
            crate::config::AcpHarnessProfileConfigFile {
                model: Some(model.into()),
                ..Default::default()
            },
        );
    }
    config
}

#[tokio::test]
async fn newer_request_stays_pending_when_the_snapshotted_turn_confirms() {
    use holon_domain::AcpModelAttempt;
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Legacy)).await;
    save_request(&runtime, Some("paused-model"));
    let write = async {
        tokio::time::timeout(
            Duration::from_secs(5),
            peer.model_attempt_started.notified(),
        )
        .await
        .expect("first model RPC");
        save_request(&runtime, Some("reloaded-model"));
        peer.release_model_attempt.notify_one();
    };
    tokio::join!(turn(&runtime, &exec, "snapshotted turn"), write);
    assert_eq!(peer.prompts().len(), 1);
    assert_eq!(peer.method_count("session/set_model"), 1);
    let view = model_view(&runtime).await;
    assert_eq!(view.requested_model.as_deref(), Some("reloaded-model"));
    assert_eq!(view.attempt, Some(AcpModelAttempt::Pending));
    assert_eq!(view.current_model.as_deref(), Some("paused-model"));
    turn(&runtime, &exec, "next turn").await;
    assert_eq!(peer.method_count("session/set_model"), 2);
    assert_eq!(peer.prompts()[0].0, peer.prompts()[1].0);
    assert_eq!(
        model_view(&runtime).await.attempt,
        Some(AcpModelAttempt::Accepted)
    );
}

fn save_request(runtime: &RuntimeHandle, model: Option<&str>) {
    let incarnation = runtime.instance_incarnation();
    runtime.runtime_db().transaction(|tx| {
        tx.execute(
            "INSERT INTO acp_model_requests VALUES ('default', ?1, 1, ?2)
             ON CONFLICT(agent_id) DO UPDATE SET revision = revision + 1, model_id = excluded.model_id",
            rusqlite::params![incarnation, model],
        )?;
        Ok(())
    }).unwrap();
}

async fn model_view(runtime: &RuntimeHandle) -> holon_domain::AcpModelView {
    let mut state = runtime.agent_state().await.unwrap();
    state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    state.execution_driver.harness_profile = Some("antigravity".into());
    runtime.project_acp_model(&mut state).await.unwrap();
    *state.acp_model.unwrap()
}

#[tokio::test]
async fn explicit_request_wins_and_can_be_switched_or_cleared_in_place() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    runtime.set_acp_config_for_test(config(Some("selected-model")));
    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Legacy)).await;
    save_request(&runtime, Some("reloaded-model"));
    turn(&runtime, &exec, "explicit request").await;
    assert_eq!(
        peer.session_meta(),
        vec![("session/new".into(), json!({"model": "reloaded-model"}))]
    );
    assert_eq!(peer.method_count("session/set_model"), 1);
    turn(&runtime, &exec, "idempotent selection").await;
    assert_eq!(peer.method_count("session/set_model"), 1);
    let view = model_view(&runtime).await;
    assert_eq!(view.attempt, Some(holon_domain::AcpModelAttempt::Accepted));
    assert_eq!(view.current_model, None);
    assert_eq!(
        view.last_confirmed_model.as_deref(),
        Some("harness-default")
    );
    save_request(&runtime, None);
    assert_eq!(
        peer.method_count("session/set_model"),
        1,
        "save is not selection"
    );
    turn(&runtime, &exec, "inherit profile").await;
    assert_eq!(peer.method_count("session/set_model"), 2);
    runtime.set_acp_config_for_test(config(None));
    turn(&runtime, &exec, "no synthetic reset").await;
    assert_eq!(peer.method_count("session/set_model"), 2);
    assert_eq!(peer.method_count("session/new"), 1);
    let prompts = peer.prompts();
    assert!(prompts.iter().all(|(id, _)| id == &prompts[0].0));
}

#[test]
fn profile_model_is_serialized_as_session_metadata() {
    let root = tempdir().unwrap();
    let exec = execution(root.path(), true);
    for (requested, expected) in [
        (None, json!({})),
        (Some("selected-model"), json!({"model": "selected-model"})),
    ] {
        let profile = resolve_profile(&config(requested), &antigravity_binding(), &exec).unwrap();
        let handshake = holon_acp::Handshake::default();
        let new = serde_json::to_value(session_new_params(&exec, &profile, &handshake)).unwrap();
        let load = serde_json::to_value(session_load_params("sess", &exec, &profile)).unwrap();
        let resume = serde_json::to_value(session_resume_params("sess", &exec, &profile)).unwrap();
        assert_eq!(new["_meta"], expected);
        assert_eq!(load["_meta"], expected);
        assert_eq!(resume["_meta"], expected);
    }
}

fn peer_config(model_behavior: TestPeerModelBehavior) -> TestPeerConfig {
    TestPeerConfig {
        supports_resume: false,
        supports_load: false,
        resume_missing: false,
        prompt_error: None,
        model_behavior,
    }
}

async fn assert_public_model(runtime: &RuntimeHandle, expected: &str) {
    let state = runtime.agent_state().await.unwrap();
    let public = crate::http_dto::SlimAgentRuntimeDto::from(&state);
    assert_eq!(
        serde_json::to_value(public).unwrap()["acp_current_model"],
        expected
    );
}

#[tokio::test]
async fn fake_harness_confirms_configured_and_default_models() {
    for (requested, behavior, set_method) in [
        (None, TestPeerModelBehavior::AcceptMeta, None),
        (
            Some("selected-model"),
            TestPeerModelBehavior::AcceptMeta,
            None,
        ),
        (
            Some("selected-model"),
            TestPeerModelBehavior::Legacy,
            Some("session/set_model"),
        ),
        (
            Some("selected-model"),
            TestPeerModelBehavior::Modern,
            Some("session/set_config_option"),
        ),
    ] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        runtime.set_acp_config_for_test(config(requested));
        let peer = install_test_peer(&runtime, peer_config(behavior)).await;
        turn(&runtime, &execution(workspace.path(), true), "use a model").await;
        let expected_meta = requested.map_or(json!({}), |model| json!({"model": model}));
        assert_eq!(
            peer.session_meta(),
            vec![("session/new".into(), expected_meta)]
        );
        for method in ["session/set_model", "session/set_config_option"] {
            assert_eq!(
                peer.method_count(method),
                usize::from(set_method == Some(method))
            );
        }
        let echoed = if matches!(behavior, TestPeerModelBehavior::Legacy) {
            "harness-default"
        } else {
            requested.unwrap_or("harness-default")
        };
        assert_public_model(&runtime, echoed).await;
    }
}

#[tokio::test]
async fn changed_model_is_revalidated_on_resume_and_load() {
    for (resume, continuation) in [(true, "session/resume"), (false, "session/load")] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let exec = execution(workspace.path(), true);
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: resume,
                supports_load: !resume,
                ..peer_config(TestPeerModelBehavior::Legacy)
            },
        )
        .await;
        runtime.set_acp_config_for_test(config(Some("selected-model")));
        turn(&runtime, &exec, "first turn").await;
        runtime.retire_acp_session("model fixture restart").await;
        runtime.set_acp_config_for_test(config(Some("reloaded-model")));
        turn(&runtime, &exec, "continue after reload").await;
        assert_eq!(
            peer.session_meta(),
            vec![
                ("session/new".into(), json!({"model": "selected-model"})),
                (continuation.into(), json!({"model": "reloaded-model"})),
            ]
        );
        assert_eq!(peer.method_count("session/set_model"), 2);
        assert_eq!(peer.prompts()[0].0, peer.prompts()[1].0);
        assert_public_model(&runtime, "harness-default").await;
    }
}

#[tokio::test]
async fn rejected_or_unsupported_model_never_prompts_the_harness() {
    for (behavior, model, hint) in [
        (
            TestPeerModelBehavior::Legacy,
            "unknown-model",
            "unknown model; run agy models",
        ),
        (
            TestPeerModelBehavior::Unsupported,
            "unknown-model",
            "unsupported method session/set_model",
        ),
        (
            TestPeerModelBehavior::Modern,
            "mismatch-model",
            "harness-default",
        ),
        (
            TestPeerModelBehavior::Modern,
            "no-echo-model",
            "did not confirm",
        ),
        (
            TestPeerModelBehavior::ModelTimeout,
            "timeout-model",
            "timed out",
        ),
    ] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        runtime.set_acp_config_for_test(config(Some(model)));
        let peer = install_test_peer(&runtime, peer_config(behavior)).await;
        let metadata = AcpTurnMetadata::resolve(
            Some("turn-acp-test"),
            0,
            None,
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .unwrap();
        let error = runtime
            .run_acp_turn(
                "default",
                "must not prompt",
                &[],
                &execution(workspace.path(), true),
                &antigravity_binding(),
                &metadata,
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("unestablished model must fail")
            .to_string();
        assert!(error.contains(model), "{error}");
        assert!(error.contains("antigravity"), "{error}");
        assert!(error.contains(hint), "{error}");
        assert_eq!(peer.method_count("session/prompt"), 0);
        assert_eq!(
            model_view(&runtime).await.attempt,
            Some(holon_domain::AcpModelAttempt::Failed),
        );
        let retained = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("model selection failure is not session loss");
        runtime.set_acp_config_for_test(config(None));
        turn(
            &runtime,
            &execution(workspace.path(), true),
            "clear and continue",
        )
        .await;
        assert_eq!(peer.prompts()[0].0, retained.resume_session_id);
        assert_eq!(peer.method_count("session/new"), 1);
    }
}
