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
fn parse_thinking_level_accepts_both_extra_and_xhigh() {
    assert_eq!(
        parse_thinking_level("extra").unwrap(),
        holon_acp::harness::ThinkingLevel::Extra
    );
    assert_eq!(
        parse_thinking_level("xhigh").unwrap(),
        holon_acp::harness::ThinkingLevel::Extra
    );
    assert!(parse_thinking_level("unknown-tier").is_err());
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
    runtime
        .runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO acp_model_requests (agent_id, incarnation, revision, model_id)
                 VALUES ('default', ?1, 1, ?2)
                 ON CONFLICT(agent_id) DO UPDATE SET revision = revision + 1, model_id = excluded.model_id",
                rusqlite::params![incarnation, model],
            )?;
            Ok(())
        })
        .unwrap();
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

#[tokio::test]
async fn model_selection_failure_lists_advertised_choices_without_retrying() {
    use holon_domain::AcpModelAttempt;

    let (_home, workspace, runtime) = acp_continuity_runtime();
    runtime.set_acp_config_for_test(config(Some("mismatch-model")));
    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Modern)).await;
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
            "list the models I could have used",
            &[],
            &execution(workspace.path(), true),
            &antigravity_binding(),
            &metadata,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("unconfirmed model fails")
        .to_string();

    assert!(error.contains("ACP model selection failed"), "{error}");
    assert!(
        error.contains("could not establish model `mismatch-model`"),
        "{error}"
    );
    assert!(
        error.contains("harness still reports model `harness-default`"),
        "{error}"
    );
    assert!(
        error.contains("`harness-default`, `selected-model`"),
        "{error}"
    );
    // Fail fast: one selection attempt, no prompt, no switch to a candidate.
    assert_eq!(peer.method_count("session/set_config_option"), 1);
    assert_eq!(peer.method_count("session/set_model"), 0);
    assert_eq!(peer.method_count("session/prompt"), 0);
    assert_eq!(
        model_view(&runtime).await.attempt,
        Some(AcpModelAttempt::Failed)
    );
}

#[tokio::test]
async fn model_selection_failure_without_advertisement_reports_cached_choices() {
    use holon_domain::AcpModelChoice;

    let (_home, workspace, runtime) = acp_continuity_runtime();
    runtime.set_acp_config_for_test(config(Some("unknown-model")));
    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Legacy)).await;
    let mut state = runtime.agent_state().await.unwrap();
    state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    state.execution_driver.harness_profile = Some(holon_acp::antigravity::NAME.into());
    let cache_key = runtime
        .acp_model_cache_key_for_state(&state)
        .expect("cache key");
    runtime
        .acp_model_cache()
        .replace(
            cache_key,
            vec![AcpModelChoice {
                id: "cached-legacy-model".into(),
                name: "Cached Legacy Model".into(),
            }],
            Default::default(),
        )
        .unwrap();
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
        .expect("unknown model fails");
    let error = format!("{error:#}");

    assert!(
        error.contains("could not establish model `unknown-model`"),
        "{error}"
    );
    assert!(error.contains("`cached-legacy-model`"), "{error}");
    assert_eq!(peer.method_count("session/set_model"), 1);
    assert_eq!(peer.method_count("session/prompt"), 0);
    let failure = model_view(&runtime)
        .await
        .failure
        .expect("failure is recorded in the model view");
    assert!(
        failure.contains("could not establish model `unknown-model`"),
        "{failure}"
    );
    assert!(failure.contains("`cached-legacy-model`"), "{failure}");
    assert!(!failure.contains('\n'), "{failure}");
}

#[test]
fn profile_model_cache_fingerprint_isolates_config_auth_and_sandbox_boundaries() {
    use crate::runtime::acp_model::compute_acp_model_cache_key_with_env;
    use crate::system::WorkspaceAccessMode;
    use std::collections::BTreeMap;
    use std::path::Path;

    let driver = crate::types::AgentExecutionDriver {
        kind: crate::types::AgentExecutionDriverKind::Acp,
        harness_profile: Some(holon_acp::antigravity::NAME.into()),
        role: None,
    };
    let base_config = crate::config::AcpConfigFile::default();
    let mut env_a = BTreeMap::from([
        ("HOME".to_string(), "/home/alice".to_string()),
        ("GEMINI_API_KEY".to_string(), "secret-key-alpha".to_string()),
        ("TERM".to_string(), "xterm-256color".to_string()),
    ]);

    let key_ws1 = compute_acp_model_cache_key_with_env(
        &driver,
        &base_config,
        Some(Path::new("/tmp/ws-1")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .expect("cache key for full_access ws-1");
    let key_ws2 = compute_acp_model_cache_key_with_env(
        &driver,
        &base_config,
        Some(Path::new("/tmp/ws-2")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .expect("cache key for full_access ws-2");
    assert_eq!(
        key_ws1, key_ws2,
        "unrestricted antigravity agents with same config/auth share cache"
    );
    assert_eq!(key_ws1.config_fingerprint.len(), 64);
    assert!(!key_ws1.config_fingerprint.contains("secret-key-alpha"));

    // Harmless non-identity host env (TERM) does not bust the fingerprint.
    env_a.insert("TERM".to_string(), "dumb".to_string());
    let key_term = compute_acp_model_cache_key_with_env(
        &driver,
        &base_config,
        Some(Path::new("/tmp/ws-1")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .unwrap();
    assert_eq!(key_ws1, key_term);

    // Changing credentials or account home isolates the cache key.
    let mut env_other_key = env_a.clone();
    env_other_key.insert("GEMINI_API_KEY".to_string(), "secret-key-beta".to_string());
    let key_other_auth = compute_acp_model_cache_key_with_env(
        &driver,
        &base_config,
        Some(Path::new("/tmp/ws-1")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_other_key,
    )
    .unwrap();
    assert_ne!(key_ws1, key_other_auth);

    // Changing profile program/args/env isolates the cache key.
    let mut cfg_program = crate::config::AcpConfigFile::default();
    cfg_program.profiles.insert(
        holon_acp::antigravity::NAME.into(),
        crate::config::AcpHarnessProfileConfigFile {
            program: Some("/custom/agy".into()),
            ..Default::default()
        },
    );
    let key_program = compute_acp_model_cache_key_with_env(
        &driver,
        &cfg_program,
        Some(Path::new("/tmp/ws-1")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .unwrap();
    assert_ne!(key_ws1, key_program);

    // Restricted sandbox isolates cache per execution root.
    let mut cfg_sandbox = crate::config::AcpConfigFile::default();
    cfg_sandbox.profiles.insert(
        holon_acp::antigravity::NAME.into(),
        crate::config::AcpHarnessProfileConfigFile {
            sandbox: Some("workspace_write".into()),
            ..Default::default()
        },
    );
    let key_sb1 = compute_acp_model_cache_key_with_env(
        &driver,
        &cfg_sandbox,
        Some(Path::new("/tmp/ws-1")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .unwrap();
    let key_sb2 = compute_acp_model_cache_key_with_env(
        &driver,
        &cfg_sandbox,
        Some(Path::new("/tmp/ws-2")),
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .unwrap();
    assert_ne!(key_sb1, key_sb2);
    assert!(compute_acp_model_cache_key_with_env(
        &driver,
        &cfg_sandbox,
        None,
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env_a,
    )
    .is_none());
}

#[tokio::test]
async fn profile_model_cache_survives_idle_retirement_and_respects_live_empty_list() {
    use holon_domain::{AcpModelChoice, AcpModelChoicesSource};

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let _peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Modern)).await;

    turn(&runtime, &exec, "populate live and cached choices").await;
    let live_view = model_view(&runtime).await;
    assert_eq!(live_view.choices_source, Some(AcpModelChoicesSource::Live));
    assert!(live_view.can_refresh_choices);
    assert!(!live_view.choices.is_empty());
    let expected_choices = live_view.choices.clone();

    // Idle retirement clears in-memory live state, but projection falls back
    // to persisted profile cache.
    runtime.retire_acp_session("idle").await;
    let cached_view = model_view(&runtime).await;
    assert_eq!(
        cached_view.choices_source,
        Some(AcpModelChoicesSource::Cached)
    );
    assert_eq!(cached_view.choices, expected_choices);
    assert_eq!(cached_view.current_model, None);

    // When a live session explicitly reports an empty choice list, projection
    // must NOT resurrect cached choices.
    *runtime.inner.acp_model_live.lock().unwrap() = Some(crate::runtime::acp_model::LiveAcpModel {
        choices: Vec::new(),
        current_model: None,
        attempt: None,
        has_thinking_advertisement: false,
        thinking_choices: Vec::new(),
        current_thinking_level: None,
        thinking_attempt: None,
    });
    let live_empty_view = model_view(&runtime).await;
    assert!(live_empty_view.choices.is_empty());
    assert_eq!(live_empty_view.choices_source, None);

    // Clearing the cache explicitly also prevents resurrection after retirement.
    let mut state = runtime.agent_state().await.unwrap();
    state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    state.execution_driver.harness_profile = Some(holon_acp::antigravity::NAME.into());
    let cache_key = runtime
        .acp_model_cache_key_for_state(&state)
        .expect("cache key");
    runtime
        .acp_model_cache()
        .replace(
            cache_key.clone(),
            Vec::<AcpModelChoice>::new(),
            Default::default(),
        )
        .unwrap();
    *runtime.inner.acp_model_live.lock().unwrap() = None;
    let after_clear = model_view(&runtime).await;
    assert!(after_clear.choices.is_empty());
    assert_eq!(after_clear.choices_source, None);

    // A full ConfigOptionUpdate that removes the model option (empty or only
    // non-model options) still counts as an explicit advertisement so stale
    // cached choices are cleared rather than resurrected after retirement.
    let mut info = holon_acp::SessionInfo::default();
    assert!(!info.has_model_advertisement());
    info.apply_config_options(vec![json!({
        "id": "mode",
        "type": "select",
        "category": "mode",
        "currentValue": "plan",
        "options": [{"value": "plan", "name": "Plan"}]
    })]);
    assert!(info.has_model_advertisement());
    assert!(info.model_choices().is_empty());
    info.apply_config_options(Vec::new());
    assert!(info.has_model_advertisement());
    assert!(info.model_choices().is_empty());
}

#[tokio::test]
async fn stale_cached_model_request_is_rejected_authoritatively_on_turn() {
    use holon_domain::{AcpModelAttempt, AcpModelChoice, AcpModelChoicesSource};

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);

    // Seed cache with a stale model id before any live turn.
    let mut state = runtime.agent_state().await.unwrap();
    state.execution_driver.kind = crate::types::AgentExecutionDriverKind::Acp;
    state.execution_driver.harness_profile = Some(holon_acp::antigravity::NAME.into());
    let cache_key = runtime
        .acp_model_cache_key_for_state(&state)
        .expect("cache key");
    runtime
        .acp_model_cache()
        .replace(
            cache_key,
            vec![AcpModelChoice {
                id: "mismatch-model".into(),
                name: "Stale Cached Model".into(),
            }],
            Default::default(),
        )
        .unwrap();
    save_request(&runtime, Some("mismatch-model"));

    let before_turn = model_view(&runtime).await;
    assert_eq!(
        before_turn.choices_source,
        Some(AcpModelChoicesSource::Cached)
    );
    assert_eq!(before_turn.attempt, Some(AcpModelAttempt::Pending));

    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Modern)).await;
    let metadata = AcpTurnMetadata::resolve(
        Some("turn-acp-stale-cache"),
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
            "must fail stale cached selection",
            &[],
            &exec,
            &antigravity_binding(),
            &metadata,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("stale cached selection must fail authoritatively");
    assert!(error.to_string().contains("mismatch-model"), "{error}");
    assert_eq!(peer.method_count("session/prompt"), 0);
    assert_eq!(
        model_view(&runtime).await.attempt,
        Some(AcpModelAttempt::Failed)
    );
}

fn save_model_and_thinking(
    runtime: &RuntimeHandle,
    model: Option<&str>,
    thinking_level: Option<&str>,
) {
    let incarnation = runtime.instance_incarnation();
    runtime
        .runtime_db()
        .transaction(|tx| {
            tx.execute(
                "INSERT INTO acp_model_requests
                    (agent_id, incarnation, revision, model_id, thinking_revision, thinking_level)
                 VALUES ('default', ?1, 1, ?2, 1, ?3)
                 ON CONFLICT(agent_id) DO UPDATE SET
                    revision = CASE WHEN model_id IS NOT excluded.model_id THEN revision + 1 ELSE revision END,
                    model_id = excluded.model_id,
                    thinking_revision = CASE WHEN thinking_level IS NOT excluded.thinking_level THEN thinking_revision + 1 ELSE thinking_revision END,
                    thinking_level = excluded.thinking_level",
                rusqlite::params![incarnation, model, thinking_level],
            )?;
            Ok(())
        })
        .unwrap();
}

fn config_with_thinking(
    model: Option<&str>,
    thinking_level: Option<&str>,
) -> crate::config::AcpConfigFile {
    let mut cfg = crate::config::AcpConfigFile::default();
    if model.is_some() || thinking_level.is_some() {
        cfg.profiles.insert(
            holon_acp::antigravity::NAME.into(),
            crate::config::AcpHarnessProfileConfigFile {
                model: model.map(str::to_owned),
                thinking_level: thinking_level.map(str::to_owned),
                ..Default::default()
            },
        );
    }
    cfg
}

#[tokio::test]
async fn tier_suffix_selects_only_the_base_when_peer_has_no_thinking_option() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    runtime.set_acp_config_for_test(config(Some("selected-model-high")));
    let peer = install_test_peer(&runtime, peer_config(TestPeerModelBehavior::Modern)).await;

    turn(&runtime, &exec, "model only").await;
    let view = model_view(&runtime).await;
    assert_eq!(view.current_model.as_deref(), Some("selected-model"));
    assert_eq!(view.current_thinking_level, None);
    assert_eq!(
        peer.config_option_calls(),
        vec![("test-model-option".into(), "selected-model".into())]
    );
}

#[tokio::test]
async fn tier_suffix_selects_base_then_thinking_unless_explicit() {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let model = Some("gemini-4-carbon-high");
    runtime.set_acp_config_for_test(config(model));
    let peer = install_test_peer(
        &runtime,
        peer_config(TestPeerModelBehavior::ModernWithThinking),
    )
    .await;

    turn(&runtime, &exec, "implied tier").await;
    let view = model_view(&runtime).await;
    assert_eq!(view.requested_model.as_deref(), model);
    assert_eq!(view.current_model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(view.current_thinking_level.as_deref(), Some("high"));
    assert_eq!(
        peer.config_option_calls(),
        vec![
            ("model".into(), "gemini-4-carbon".into()),
            ("thought_level".into(), "high".into()),
        ]
    );

    runtime.set_acp_config_for_test(config_with_thinking(model, Some("low")));
    turn(&runtime, &exec, "explicit profile tier").await;
    assert_eq!(
        model_view(&runtime).await.current_thinking_level.as_deref(),
        Some("low")
    );
    save_model_and_thinking(&runtime, None, Some("extra"));
    turn(&runtime, &exec, "explicit agent tier").await;
    assert_eq!(
        model_view(&runtime).await.current_thinking_level.as_deref(),
        Some("xhigh")
    );
    assert_eq!(peer.config_option_calls().len(), 4);
}

#[tokio::test]
async fn thinking_level_hot_switches_in_place_and_maps_profile_extra_to_xhigh() {
    use holon_domain::{AcpModelAttempt, AcpModelSource};

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    runtime.set_acp_config_for_test(config_with_thinking(None, Some("extra")));
    let peer = install_test_peer(
        &runtime,
        peer_config(TestPeerModelBehavior::ModernWithThinking),
    )
    .await;

    // Turn 1: Profile thinking_level = "extra" maps to wire "xhigh" via session/set_config_option.
    turn(&runtime, &exec, "profile extra").await;
    assert_eq!(peer.handshakes(), 1);
    assert_eq!(peer.method_count("session/new"), 1);
    assert_eq!(
        peer.config_option_calls(),
        vec![("thought_level".into(), "xhigh".into())]
    );
    let view = model_view(&runtime).await;
    assert_eq!(view.thinking_source, Some(AcpModelSource::Profile));
    assert_eq!(view.requested_thinking_level.as_deref(), Some("extra"));
    assert_eq!(view.thinking_attempt, Some(AcpModelAttempt::Confirmed));
    assert_eq!(view.current_thinking_level.as_deref(), Some("xhigh"));
    assert_eq!(view.last_confirmed_thinking_level.as_deref(), Some("xhigh"));
    assert_eq!(view.thinking_choices.len(), 4);

    // Turn 2: Hot-reload Profile thinking_level to "low" — must NOT kill/rebuild resident!
    runtime.set_acp_config_for_test(config_with_thinking(None, Some("low")));
    turn(&runtime, &exec, "profile hot reload").await;
    assert_eq!(
        peer.handshakes(),
        1,
        "changing thinking_level on a configOptions harness must not rebuild resident"
    );
    assert_eq!(peer.method_count("session/new"), 1);
    assert_eq!(
        peer.config_option_calls(),
        vec![
            ("thought_level".into(), "xhigh".into()),
            ("thought_level".into(), "low".into()),
        ]
    );
    let view = model_view(&runtime).await;
    assert_eq!(view.current_thinking_level.as_deref(), Some("low"));
    assert_eq!(view.thinking_attempt, Some(AcpModelAttempt::Confirmed));

    // Turn 3: Agent override beats Profile and hot-switches in-place without rebuilding resident.
    save_model_and_thinking(&runtime, None, Some("medium"));
    turn(&runtime, &exec, "agent override").await;
    assert_eq!(peer.handshakes(), 1);
    let view = model_view(&runtime).await;
    assert_eq!(view.thinking_source, Some(AcpModelSource::Agent));
    assert_eq!(view.requested_thinking_level.as_deref(), Some("medium"));
    assert_eq!(view.current_thinking_level.as_deref(), Some("medium"));
    assert_eq!(view.thinking_attempt, Some(AcpModelAttempt::Confirmed));
}

#[tokio::test]
async fn run_acp_turn_selects_model_before_thinking_and_reports_cross_model_failures() {
    use holon_domain::{AcpModelAttempt, AcpModelSource};

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let peer = install_test_peer(
        &runtime,
        peer_config(TestPeerModelBehavior::ModernWithThinking),
    )
    .await;

    // Turn 1: Explicitly switch to claude-opus-5-5 (3 tiers: low/medium/high) AND set thinking = medium.
    save_model_and_thinking(&runtime, Some("claude-opus-5-5"), Some("medium"));
    turn(&runtime, &exec, "model then thinking").await;
    assert_eq!(
        peer.config_option_calls(),
        vec![
            ("model".into(), "claude-opus-5-5".into()),
            ("thought_level".into(), "medium".into()),
        ],
        "select_session_model must execute before select_session_thinking_level"
    );
    let view = model_view(&runtime).await;
    assert_eq!(view.current_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(view.current_thinking_level.as_deref(), Some("medium"));
    assert_eq!(view.thinking_choices.len(), 3);

    // Turn 2: Request unsupported "xhigh" on 3-tier claude-opus-5-5 -> must report thinking_attempt: Failed
    // with valid choices instead of silently succeeding.
    save_model_and_thinking(&runtime, Some("claude-opus-5-5"), Some("xhigh"));
    let metadata = AcpTurnMetadata::resolve(
        Some("turn-acp-invalid-thinking"),
        0,
        None,
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .unwrap();
    let err = runtime
        .run_acp_turn(
            "default",
            "should fail invalid thinking",
            &[],
            &exec,
            &antigravity_binding(),
            &metadata,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("unsupported thinking level must fail")
        .to_string();
    assert!(err.contains("`low`, `medium`, `high`"), "{err}");
    let failed_view = model_view(&runtime).await;
    assert_eq!(failed_view.thinking_source, Some(AcpModelSource::Agent));
    assert_eq!(failed_view.thinking_attempt, Some(AcpModelAttempt::Failed));
    assert!(
        failed_view
            .thinking_failure
            .as_deref()
            .is_some_and(|msg| msg.contains("`low`, `medium`, `high`")),
        "{failed_view:?}"
    );
    assert_eq!(failed_view.thinking_choices.len(), 3);
    assert_eq!(
        peer.handshakes(),
        1,
        "resident must stay alive on thinking failure"
    );

    // Turn 3: Switch to Orchestrator (no thought_level) with no thinking override ->
    // live view must return empty thinking_choices (must NOT fall back to cached 4-tier choices).
    save_model_and_thinking(&runtime, Some("gemini-pro-orchestrator"), None);
    turn(&runtime, &exec, "switch to orchestrator").await;
    let orch_view = model_view(&runtime).await;
    assert_eq!(
        orch_view.current_model.as_deref(),
        Some("gemini-pro-orchestrator")
    );
    assert!(
        orch_view.thinking_choices.is_empty(),
        "live Orchestrator must expose empty thinking_choices without falling back to cache"
    );
    assert_eq!(orch_view.current_thinking_level, None);
    assert_eq!(orch_view.last_confirmed_thinking_level, None);
}

#[tokio::test]
async fn clearing_thinking_level_restores_harness_default_on_next_turn() {
    use holon_domain::{AcpModelAttempt, AcpModelSource};

    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let peer = install_test_peer(
        &runtime,
        peer_config(TestPeerModelBehavior::ModernWithThinking),
    )
    .await;

    // Turn 1: Override thinking_level to "low" (harness default is "high").
    save_model_and_thinking(&runtime, None, Some("low"));
    turn(&runtime, &exec, "override low").await;
    let view = model_view(&runtime).await;
    assert_eq!(view.thinking_source, Some(AcpModelSource::Agent));
    assert_eq!(view.current_thinking_level.as_deref(), Some("low"));
    assert_eq!(view.thinking_attempt, Some(AcpModelAttempt::Confirmed));

    // Turn 2: Clear thinking_level override -> next turn must actively restore
    // harness default ("high") via session/set_config_option instead of keeping "low".
    save_model_and_thinking(&runtime, None, None);
    turn(&runtime, &exec, "clear back to harness default").await;
    assert_eq!(
        peer.handshakes(),
        1,
        "resetting to known harness default should happen in-place without process restart"
    );
    assert_eq!(
        peer.config_option_calls(),
        vec![
            ("thought_level".into(), "low".into()),
            ("thought_level".into(), "high".into()),
        ]
    );
    let cleared = model_view(&runtime).await;
    assert_eq!(cleared.requested_thinking_level, None);
    assert_eq!(cleared.thinking_source, Some(AcpModelSource::Harness));
    assert_eq!(cleared.thinking_attempt, None);
    assert_eq!(cleared.current_thinking_level.as_deref(), Some("high"));
    assert_eq!(
        cleared.last_confirmed_thinking_level.as_deref(),
        Some("high")
    );
}

#[tokio::test]
async fn model_switch_invalidates_prior_thinking_attempt_and_legacy_rejects_invalid_thinking() {
    use holon_domain::AcpModelAttempt;

    // 1. Switching model invalidates prior model's confirmed thinking_attempt until next turn.
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let _peer = install_test_peer(
        &runtime,
        peer_config(TestPeerModelBehavior::ModernWithThinking),
    )
    .await;
    save_model_and_thinking(&runtime, Some("gemini-4-neon"), Some("high"));
    turn(&runtime, &exec, "confirm high on neon").await;
    assert_eq!(
        model_view(&runtime).await.thinking_attempt,
        Some(AcpModelAttempt::Confirmed)
    );
    save_model_and_thinking(&runtime, Some("claude-opus-5-5"), Some("high"));
    assert_eq!(
        model_view(&runtime).await.thinking_attempt,
        Some(AcpModelAttempt::Pending),
        "switching model must invalidate prior model's thinking_attempt before next turn"
    );

    // 2. Legacy harness without configOptions must fail unknown thinking_level instead of
    //    silently reporting Accepted.
    let (_home2, workspace2, runtime2) = acp_continuity_runtime();
    let exec2 = execution(workspace2.path(), true);
    let _legacy_peer =
        install_test_peer(&runtime2, peer_config(TestPeerModelBehavior::Legacy)).await;
    save_model_and_thinking(&runtime2, None, Some("bogus-tier"));
    let metadata = AcpTurnMetadata::resolve(
        Some("turn-legacy-invalid-thinking"),
        0,
        None,
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )
    .unwrap();
    let err = runtime2
        .run_acp_turn(
            "default",
            "must fail invalid legacy thinking",
            &[],
            &exec2,
            &antigravity_binding(),
            &metadata,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("unknown thinking_level on legacy harness must fail")
        .to_string();
    assert!(err.contains("bogus-tier"), "{err}");
    assert_eq!(
        model_view(&runtime2).await.thinking_attempt,
        Some(AcpModelAttempt::Failed)
    );
}
