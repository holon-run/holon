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
        assert_public_model(&runtime, requested.unwrap_or("harness-default")).await;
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
        assert_public_model(&runtime, "reloaded-model").await;
    }
}

#[tokio::test]
async fn rejected_or_unsupported_model_never_prompts_the_harness() {
    for (behavior, hint) in [
        (
            TestPeerModelBehavior::Legacy,
            "unknown model; run agy models",
        ),
        (
            TestPeerModelBehavior::Unsupported,
            "unsupported method session/set_model",
        ),
    ] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        runtime.set_acp_config_for_test(config(Some("unknown-model")));
        let peer = install_test_peer(&runtime, peer_config(behavior)).await;
        let metadata =
            AcpTurnMetadata::resolve(Some("turn-acp-test"), 0, None, None, None).unwrap();
        let error = runtime
            .run_acp_turn(
                "default",
                "must not prompt",
                &execution(workspace.path(), true),
                &antigravity_binding(),
                &metadata,
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("unestablished model must fail")
            .to_string();
        assert!(error.contains("unknown-model"), "{error}");
        assert!(error.contains("antigravity"), "{error}");
        assert!(error.contains(hint), "{error}");
        assert_eq!(peer.method_count("session/prompt"), 0);
        assert!(runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .is_none());
    }
}
