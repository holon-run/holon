fn serve_profile_plan(
    cli: &[&str],
    environment: &[&str],
    profile: Option<&DaemonServeProfile>,
) -> Result<ResolvedDaemonServePlan> {
    let parse = |args: &[&str]| {
        parse_serve_options_from_args(&args.iter().map(OsString::from).collect::<Vec<_>>())
    };
    let parsed_environment = parse(environment)?;
    let environment_listen_source = parsed_environment
        .listen
        .is_some()
        .then_some("HOLON_HTTP_ADDR");
    resolve_daemon_serve_plan_with_inputs(
        test_config(),
        parse(cli)?,
        profile,
        None,
        parsed_environment,
        environment_listen_source,
        false,
    )
}

fn serve_profile_plan_with_environment_listen(
    cli: &[&str],
    environment_listen: Option<&str>,
    environment_listen_source: Option<&'static str>,
    profile: Option<&DaemonServeProfile>,
) -> Result<ResolvedDaemonServePlan> {
    let mut environment = parse_serve_options_from_args(&[])?;
    environment.listen = environment_listen.map(str::to_string);
    resolve_daemon_serve_plan_with_inputs(
        test_config(),
        parse_serve_options_from_args(&cli.iter().map(OsString::from).collect::<Vec<_>>())?,
        profile,
        None,
        environment,
        environment_listen_source,
        false,
    )
}

#[test]
fn port_env_listen_parses_platform_port_convention() {
    assert_eq!(port_env_listen(None).unwrap(), None);
    assert_eq!(port_env_listen(Some("".into())).unwrap(), None);
    assert_eq!(port_env_listen(Some("  ".into())).unwrap(), None);
    assert_eq!(
        port_env_listen(Some("8081".into())).unwrap().as_deref(),
        Some("0.0.0.0:8081")
    );
    assert_eq!(
        port_env_listen(Some(" 8081 ".into())).unwrap().as_deref(),
        Some("0.0.0.0:8081")
    );
    for invalid in ["http", "8081.5", "70000", "-1"] {
        let error = port_env_listen(Some(invalid.into())).unwrap_err();
        assert!(
            error.to_string().contains("PORT must be a port number"),
            "invalid value {invalid} must fail fast, got: {error}"
        );
    }
}

#[test]
fn serve_listen_priority_explicit_over_port_env_over_defaults() {
    // Explicit --listen outranks the PORT environment tier.
    let explicit_listen = serve_profile_plan_with_environment_listen(
        &["--listen", "127.0.0.1:9001"],
        Some("0.0.0.0:8081"),
        Some("PORT"),
        None,
    )
    .unwrap();
    assert_eq!(explicit_listen.config.http_addr, "127.0.0.1:9001");

    // Explicit --port outranks the PORT environment tier as well.
    let explicit_port = serve_profile_plan_with_environment_listen(
        &["--port", "9002"],
        Some("0.0.0.0:8081"),
        Some("PORT"),
        None,
    )
    .unwrap();
    assert_eq!(explicit_port.config.http_addr, "127.0.0.1:9002");

    // PORT outranks an inherited serve profile, so a persistent
    // HOLON_HOME cannot pin an old port across redeployments.
    let initial = serve_profile_plan(
        &["--listen", "0.0.0.0:7000", "--token", "profile-secret"],
        &[],
        None,
    )
    .unwrap();
    let port_tier = serve_profile_plan_with_environment_listen(
        &["--token", "tier-secret"],
        Some("0.0.0.0:8081"),
        Some("PORT"),
        Some(&initial.profile),
    )
    .unwrap();
    assert_eq!(port_tier.config.http_addr, "0.0.0.0:8081");
    assert_eq!(port_tier.profile.listen.as_deref(), Some("0.0.0.0:8081"));
    assert!(port_tier.startup_summary.contains("PORT(listen)"));

    // PORT never weakens the non-loopback authentication requirement.
    let error =
        serve_profile_plan_with_environment_listen(&[], Some("0.0.0.0:8081"), Some("PORT"), None)
            .err()
            .unwrap();
    assert!(error.to_string().contains("requires --token"));

    // Without flags and without PORT the loopback default is unchanged.
    let plain = serve_profile_plan(&[], &[], None).unwrap();
    assert_eq!(plain.config.http_addr, "127.0.0.1:7878");
    assert_eq!(plain.profile.listen.as_deref(), Some("127.0.0.1:7878"));
}

#[test]
fn serve_profile_cli_env_and_inheritance_preserve_field_groups() {
    let initial = serve_profile_plan(
        &["--listen", "0.0.0.0:8787", "--token", "first-secret"],
        &[],
        None,
    )
    .unwrap();
    let inherited =
        serve_profile_plan(&[], &["--token", "second-secret"], Some(&initial.profile)).unwrap();
    assert_eq!(inherited.config.http_addr, "0.0.0.0:8787");
    assert_eq!(inherited.profile.listen, initial.profile.listen);
    let overridden = serve_profile_plan(
        &["--port", "9898"],
        &["--listen", "127.0.0.1:9797", "--token", "second-secret"],
        Some(&initial.profile),
    )
    .unwrap();
    assert_eq!(overridden.config.http_addr, "127.0.0.1:9898");
    assert_eq!(overridden.profile.listen, None);
    assert_eq!(overridden.profile.port, Some(9898));
    let encoded = serde_json::to_string(&overridden.profile).unwrap();
    assert!(!encoded.contains("first-secret"));
    assert!(!encoded.contains("second-secret"));
    assert!(overridden.startup_summary.contains("base=profile"));
    assert!(overridden.startup_summary.contains("CLI overrides=port"));
    assert!(overridden
        .startup_summary
        .contains("HOLON_CONTROL_TOKEN(authentication)"));
    assert!(!overridden.startup_summary.contains("second-secret"));
    assert!(!overridden
        .serve_args
        .iter()
        .any(|arg| arg == "second-secret"));
}

#[test]
fn serve_profile_preserves_ephemeral_port_intent() {
    let args = ["--listen", "127.0.0.1:0"];
    for initial in [
        serve_profile_plan(&args, &[], None),
        serve_profile_plan(&[], &args, None),
    ] {
        let initial = initial.unwrap();
        assert_eq!(initial.config.http_addr, "127.0.0.1:0");
        assert_eq!(initial.profile.listen.as_deref(), Some("127.0.0.1:0"));
        assert_eq!(initial.profile.port, None);
        let encoded = serde_json::to_vec(&initial.profile).unwrap();
        let saved: DaemonServeProfile = serde_json::from_slice(&encoded).unwrap();
        saved.validate().unwrap();
        let inherited = serve_profile_plan(&[], &[], Some(&saved)).unwrap();
        assert_eq!(inherited.config.http_addr, "127.0.0.1:0");
        assert_eq!(inherited.profile, initial.profile);
        let reparsed = parse_serve_options_from_args(&inherited.serve_args).unwrap();
        assert_eq!(reparsed.listen, initial.profile.listen);
        assert_eq!(reparsed.port, initial.profile.port);
    }
    assert!(serve_profile_plan(&["--port", "0"], &[], None).is_err());
}

#[test]
fn serve_profile_external_authentication_never_downgrades_on_loopback() {
    let initial = serve_profile_plan(&["--token", "initial-secret"], &[], None).unwrap();
    assert_eq!(initial.config.http_addr, "127.0.0.1:7878");
    let error = serve_profile_plan(&[], &[], Some(&initial.profile))
        .err()
        .unwrap();
    assert!(error
        .to_string()
        .contains("saved daemon authentication requires"));
    let reset = serve_profile_plan(&["--reset-serve-options"], &[], None).unwrap();
    assert_eq!(
        reset.profile.authentication,
        ServeProfileAuthentication::None
    );
    assert_eq!(reset.config.control_token, None);
}

#[test]
fn serve_profile_relative_paths_and_auth_only_override_are_stable() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let token_file = directory.path().join("token");
    fs::write(&token_file, "file-secret").unwrap();
    let initial = serve_profile_plan(
        &[
            "--access",
            "lan",
            "--host",
            "lab.example.test",
            "--listen",
            "0.0.0.0:8787",
            "--advertise",
            "https://lab.example.test",
            "--token-file",
            token_file.to_str().unwrap(),
            "--web-dist",
            ".",
        ],
        &[],
        None,
    )
    .unwrap();
    assert!(initial.profile.web_dist.as_ref().unwrap().is_absolute());
    let ServeProfileAuthentication::TokenFile { path } = &initial.profile.authentication else {
        panic!("expected token-file authentication");
    };
    assert!(path.is_absolute());
    let next =
        serve_profile_plan(&["--token", "inline-secret"], &[], Some(&initial.profile)).unwrap();
    assert_eq!(next.config.http_addr, initial.config.http_addr);
    assert_eq!(next.profile.advertise, initial.profile.advertise);
    assert_eq!(next.profile.web_dist, initial.profile.web_dist);
    assert_eq!(
        next.profile.desktop_integration,
        initial.profile.desktop_integration
    );
    assert_eq!(
        next.profile.authentication,
        ServeProfileAuthentication::ExternalRequired
    );
}

#[test]
fn serve_profile_explicit_local_access_closes_inherited_wildcard() {
    let initial = serve_profile_plan(
        &[
            "--access",
            "lan",
            "--host",
            "lab.example.test",
            "--listen",
            "0.0.0.0:8787",
            "--token",
            "secret",
        ],
        &[],
        None,
    )
    .unwrap();
    for access in ["local", "tunnel"] {
        let next = serve_profile_plan(
            &["--access", access, "--token", "secret"],
            &[],
            Some(&initial.profile),
        )
        .unwrap();
        assert_eq!(next.config.http_addr, "127.0.0.1:8787");
        assert_eq!(next.profile.advertise, None);
    }
}

#[test]
fn serve_profile_bind_overrides_invalidate_inherited_advertise() {
    let initial = serve_profile_plan(
        &[
            "--access",
            "lan",
            "--host",
            "lab.example.test",
            "--port",
            "8787",
            "--advertise",
            "https://old.example.test",
            "--token",
            "secret",
        ],
        &[],
        None,
    )
    .unwrap();
    let next = serve_profile_plan(
        &[],
        &["--listen", "0.0.0.0:9898", "--token", "secret"],
        Some(&initial.profile),
    )
    .unwrap();
    assert_eq!(
        next.profile.advertise.as_deref(),
        Some("http://lab.example.test:9898")
    );
    let explicit = serve_profile_plan(
        &["--advertise", "https://explicit.example.test"],
        &["--listen", "0.0.0.0:9898", "--token", "secret"],
        Some(&initial.profile),
    )
    .unwrap();
    assert_eq!(
        explicit.profile.advertise.as_deref(),
        Some("https://explicit.example.test")
    );
}

#[test]
fn serve_profile_invalid_inputs_are_rejected_before_acceptance() {
    for args in [
        vec!["--token", ""],
        vec!["--listen", "127.0.0.1:8787", "--port", "9898"],
        vec!["--listen", "not-an-address"],
        vec!["--advertise", "https://user:password@example.test"],
        vec!["--token", "secret", "--token-file", "/missing"],
    ] {
        assert!(serve_profile_plan(&args, &[], None).is_err(), "{args:?}");
    }
}

#[test]
fn serve_profile_desktop_false_and_required_policy_are_preserved() {
    let mut initial = serve_profile_plan(&[], &[], None).unwrap().profile;
    initial.desktop_integration = true;
    let next = serve_profile_plan(&["--desktop-integration=false"], &[], Some(&initial)).unwrap();
    assert!(!next.profile.desktop_integration);
    initial.desktop_integration = false;
    initial.control_auth_mode = RuntimeControlAuthMode::Required;
    assert!(serve_profile_plan(&[], &[], Some(&initial)).is_err());
}

#[test]
fn serve_profile_desktop_hint_only_initializes_without_history() {
    let hint = "--desktop-integration-if-unconfigured";
    let fresh = serve_profile_plan(&[hint], &[], None);
    if cfg!(target_os = "macos") {
        assert!(fresh.unwrap().profile.desktop_integration);
    } else {
        assert!(fresh
            .err()
            .unwrap()
            .to_string()
            .contains("desktop integration requires macOS"));
    }
    let mut saved = serve_profile_plan(&[], &[], None).unwrap().profile;
    let inherited = serve_profile_plan(&[hint], &[], Some(&saved)).unwrap();
    assert!(!inherited.profile.desktop_integration);
    assert_eq!(inherited.profile, saved);
    saved.desktop_integration = true;
    for profile in [None, Some(&saved)] {
        let explicit =
            serve_profile_plan(&[hint, "--desktop-integration=false"], &[], profile).unwrap();
        assert!(!explicit.profile.desktop_integration);
    }
    let explicit = serve_profile_plan(&[hint, "--desktop-integration=true"], &[], None);
    if cfg!(target_os = "macos") {
        assert!(explicit.unwrap().profile.desktop_integration);
    } else {
        assert!(explicit
            .err()
            .unwrap()
            .to_string()
            .contains("desktop integration requires macOS"));
    }
    for args in [vec![], vec!["--desktop-integration=false"]] {
        let config = test_config();
        let metadata = runtime_metadata_with_serve_args(&config, args, false);
        let plan = resolve_daemon_serve_plan_with_inputs(
            config,
            parse_serve_options_from_args(&[hint.into()]).unwrap(),
            None,
            Some(&metadata),
            parse_serve_options_from_args(&[]).unwrap(),
            None,
            false,
        )
        .unwrap();
        assert!(!plan.profile.desktop_integration);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn serve_profile_desktop_hint_observes_profile_created_while_waiting_for_lock() {
    let home = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.home_dir = home.path().to_path_buf();
    config.data_dir = config.home_dir.clone();
    config.socket_path = config.home_dir.join("run/holon.sock");
    let lock =
        RuntimeDbLock::try_lock(holon::daemon::daemon_paths(&config).lifecycle_lock_path).unwrap();
    assert!(holon::daemon::load_serve_profile(&config)
        .unwrap()
        .is_none());
    let request =
        parse_serve_options_from_args(&["--desktop-integration-if-unconfigured".into()]).unwrap();
    let pending = prepare_serve_with_profile(&config, false, |profile, metadata| {
        resolve_daemon_serve_plan_with_inputs(
            config.clone(),
            request,
            profile,
            metadata,
            parse_serve_options_from_args(&[])?,
            None,
            false,
        )
    });
    tokio::pin!(pending);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("request must wait for the lifecycle lock"),
        _ = std::future::ready(()) => {}
    }
    let saved = serve_profile_plan(&["--desktop-integration=false"], &[], None)
        .unwrap()
        .profile;
    holon::daemon::persist_serve_profile(&config, &saved).unwrap();
    drop(lock);
    let (plan, registration_lock) =
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut pending)
            .await
            .unwrap()
            .unwrap();
    assert!(!plan.profile.desktop_integration);
    assert_eq!(plan.profile, saved);
    assert_eq!(
        holon::daemon::load_serve_profile(&config).unwrap(),
        Some(saved)
    );
    drop(registration_lock);
}

#[test]
fn serve_profile_desktop_hint_rejects_reset_and_legacy_replay() {
    let hint = OsString::from("--desktop-integration-if-unconfigured");
    assert!(
        parse_serve_options_from_args(&[hint.clone(), "--reset-serve-options".into(),]).is_err()
    );
    let mut request = parse_serve_options_from_args(&[hint]).unwrap();
    request.reset_serve_options = true;
    let error = resolve_daemon_serve_plan_with_inputs(
        test_config(),
        request,
        None,
        None,
        parse_serve_options_from_args(&[]).unwrap(),
        None,
        false,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("cannot be combined"));
    let config = test_config();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec!["--desktop-integration-if-unconfigured"],
        false,
    );
    let error = resolve_recorded_daemon_serve_plan(&config, &metadata)
        .err()
        .unwrap();
    assert!(error
        .to_string()
        .contains("legacy daemon metadata must not contain --desktop-integration-if-unconfigured"));

    // The domain envelope must not echo the recorded arguments.
    let envelope = holon::daemon_cli::DaemonEnvelope::from_anyhow("daemon.start", &error);
    assert_eq!(
        envelope.exit_code(),
        holon::daemon_cli::exit_codes::DOMAIN_FAILURE
    );
    let failure = envelope.error.expect("domain failure carries an error");
    assert_eq!(failure.kind, holon::daemon_cli::DaemonErrorKind::Domain);
    assert_eq!(failure.code, "invalid_legacy_daemon_metadata");
    assert!(!failure
        .message
        .contains("desktop-integration-if-unconfigured"));
}

#[test]
fn serve_profile_desktop_hint_is_request_only() {
    for command in [
        vec!["serve"],
        vec!["daemon", "start"],
        vec!["daemon", "restart"],
    ] {
        let cli = Cli::try_parse_from(
            ["holon"]
                .into_iter()
                .chain(command)
                .chain(["--desktop-integration-if-unconfigured"]),
        )
        .unwrap();
        let options = match cli.command {
            Commands::Serve { options }
            | Commands::Daemon {
                command:
                    DaemonCommands::Start { options, .. } | DaemonCommands::Restart { options, .. },
            } => options,
            _ => panic!("expected lifecycle request"),
        };
        assert!(options.desktop_integration_if_unconfigured);
        assert_eq!(options.desktop_integration, None);
        assert!(!explicit_serve_fields(&options).contains(&"desktop_integration"));
        let launch = serve_args_for_options(&options);
        assert!(launch.args.is_empty());
        let recorded = safe_serve_args_for_metadata(&launch.args);
        assert!(recorded.is_empty());
        let replayed = parse_serve_options_from_args(&launch.args).unwrap();
        assert!(!replayed.desktop_integration_if_unconfigured);
        let merged = merge_serve_options(replayed, options);
        assert!(!merged.desktop_integration_if_unconfigured);
    }
    let plan = serve_profile_plan(
        &[
            "--desktop-integration-if-unconfigured",
            "--desktop-integration=false",
        ],
        &[],
        None,
    )
    .unwrap();
    let json = serde_json::to_value(&plan.profile).unwrap();
    assert!(json.get("desktop_integration_if_unconfigured").is_none());
    assert!(!options_from_profile(&plan.profile).desktop_integration_if_unconfigured);
}

#[test]
fn desktop_serve_option_roundtrips_and_can_be_disabled_on_restart() {
    let enabled =
        parse_serve_options_from_args(&[OsString::from("--desktop-integration")]).unwrap();
    assert_eq!(enabled.desktop_integration, Some(true));
    let args = serve_args_for_options(&enabled).args;
    assert!(args.contains(&OsString::from("--desktop-integration=true")));
    let inherited = parse_serve_options_from_args(&args).unwrap();
    let disabled =
        parse_serve_options_from_args(&[OsString::from("--desktop-integration=false")]).unwrap();
    assert_eq!(
        merge_serve_options(inherited, disabled).desktop_integration,
        Some(false)
    );
    assert_eq!(
        parse_serve_options_from_args(&[])
            .unwrap()
            .desktop_integration,
        None
    );
}

use super::*;
use holon::{
    cli::RuntimeDbDebugCommands,
    config::{provider_registry_for_tests, AltScreenMode, ModelRouteRef},
    runtime_db::RuntimeDb,
};

fn test_config() -> AppConfig {
    let home = tempfile::tempdir().unwrap().keep();
    let workspace = tempfile::tempdir().unwrap().keep();
    AppConfig {
        default_agent_id: "default".into(),
        default_agent_explicitly_configured: false,
        http_addr: "127.0.0.1:7878".into(),
        callback_base_url: "http://127.0.0.1:7878".into(),
        user_home_dir: None,
        home_dir: home.clone(),
        data_dir: home.clone(),
        socket_path: home.join("run").join("holon.sock"),
        workspace_dir: workspace,
        context_window_messages: 8,
        context_window_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 16_384,
        compaction_trigger_estimated_tokens: 8_192,
        compaction_keep_recent_estimated_tokens: 2_048,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        control_token: Some("secret".into()),
        control_auth_mode: ControlAuthMode::Auto,
        auth: Default::default(),
        api_cors: Default::default(),
        api_projection: Default::default(),
        local_apps: Default::default(),
        config_file_path: home.join("config.json"),
        stored_config: Default::default(),
        default_model: ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap(),
        fallback_models: Vec::new(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: 8_000,
        max_tool_output_tokens: 64_000,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        daemon_disk_monitor: Default::default(),
        disable_provider_fallback: false,
        tui_alternate_screen: AltScreenMode::Auto,
        validated_model_overrides: Default::default(),
        validated_unknown_model_fallback: None,
        model_discovery_cache: Default::default(),
        providers: provider_registry_for_tests(None, Some("dummy"), home.join(".codex")),
        web_config: holon::web::WebConfig::default(),
    }
}

#[test]
fn authority_class_for_cli_context_requires_inherited_authority_for_agents() {
    let incomplete = AgentInvocationContext {
        inherited_authority_class: None,
        ..trigger_caller_context()
    };
    for (case, context, expected) in [
        (
            "context free",
            None,
            Some(AuthorityClass::OperatorInstruction),
        ),
        (
            "inherited",
            Some(trigger_caller_context()),
            Some(AuthorityClass::RuntimeInstruction),
        ),
        ("missing authority", Some(incomplete), None),
    ] {
        let result = authority_class_for_cli_context(context);
        if let Some(expected) = expected {
            assert_eq!(
                result.unwrap_or_else(|err| panic!("case={case}: {err}")),
                expected,
                "case={case}"
            );
        } else {
            let err = result
                .expect_err(&format!("case={case}: must not fall back to operator"))
                .to_string();
            assert!(
                err.contains(HOLON_CALLER_AUTHORITY_CLASS_ENV),
                "case={case}: {err}"
            );
            assert!(err.contains("operator authority"), "case={case}: {err}");
        }
    }
}

#[test]
fn trigger_status_json_projects_sanitized_single_resource() {
    let response = serde_json::json!({
        "items": [
            {
                "external_trigger_id": "trigger-1",
                "delivery_mode": "wake_hint",
                "status": "active",
                "created_at": "2026-12-01T00:00:00Z",
                "revoked_at": serde_json::Value::Null,
                "token_fingerprint": "0123456789abcdef",
            }
        ],
        "callback_base_url_is_loopback": true,
    });
    let status = trigger_status_json(&response);
    assert_eq!(status["enabled"], true);
    assert_eq!(status["status"], "active");
    assert_eq!(status["external_trigger_id"], "trigger-1");
    assert_eq!(status["delivery_mode"], "wake_hint");
    assert_eq!(status["token_fingerprint"], "0123456789abcdef");
    assert_eq!(status["callback_base_url_is_loopback"], true);
    assert!(status.get("trigger_url").is_none());

    let empty = trigger_status_json(&serde_json::json!({
        "items": [],
        "callback_base_url_is_loopback": false,
    }));
    assert_eq!(empty["enabled"], false);
    assert!(empty["status"].is_null());
    assert!(empty["external_trigger_id"].is_null());
    assert!(empty["delivery_mode"].is_null());
    assert!(empty["token_fingerprint"].is_null());
    assert!(empty["created_at"].is_null());
    assert_eq!(empty["callback_base_url_is_loopback"], false);
}

fn trigger_caller_context() -> AgentInvocationContext {
    AgentInvocationContext {
        caller_agent_id: "agent-a".into(),
        source_task_id: None,
        source_turn_id: None,
        source_work_item_id: None,
        source_activation_id: None,
        inherited_authority_class: Some(AuthorityClass::RuntimeInstruction),
    }
}

#[tokio::test]
async fn trigger_agent_scope_prefers_explicit_target() -> anyhow::Result<()> {
    let client = LocalClient::new(test_config())?;
    assert_eq!(
        control_target(&client, Some("agent-b"), Some("agent-a")).await?,
        "agent-b"
    );
    assert_eq!(
        control_target(&client, None, Some("agent-a")).await?,
        "agent-a"
    );
    Ok(())
}

#[test]
fn tailnet_host_is_client_visible_not_listen_socket() {
    let mut config = test_config();
    let advertise = apply_serve_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: Some(ServeAccess::Tailnet),
            host: Some("lab.tailnet.ts.net".into()),
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
    )
    .unwrap();

    assert_eq!(config.http_addr, "0.0.0.0:7878");
    assert_eq!(advertise.as_deref(), Some("http://lab.tailnet.ts.net:7878"));
    assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
    assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
}

#[test]
fn lan_port_updates_listen_and_advertise_urls() {
    let mut config = test_config();
    let advertise = apply_serve_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: Some(ServeAccess::Lan),
            host: Some("192.168.1.10".into()),
            listen: None,
            port: Some(8787),
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
    )
    .unwrap();

    assert_eq!(config.http_addr, "192.168.1.10:8787");
    assert_eq!(advertise.as_deref(), Some("http://192.168.1.10:8787"));
    assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
    assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
}

#[test]
fn daemon_start_accepts_and_forwards_serve_options() {
    let cli = Cli::parse_from([
        "holon",
        "daemon",
        "start",
        "--access",
        "lan",
        "--host",
        "192.168.1.10",
        "--port",
        "8787",
        "--token-file",
        "/tmp/holon.token",
    ]);
    let Commands::Daemon {
        command: DaemonCommands::Start { options, .. },
    } = cli.command
    else {
        panic!("expected daemon start command");
    };

    assert_eq!(options.access, Some(ServeAccess::Lan));
    let serve_launch = serve_args_for_options(&options);
    assert_eq!(
        serve_launch.args,
        vec![
            OsString::from("--access"),
            OsString::from("lan"),
            OsString::from("--host"),
            OsString::from("192.168.1.10"),
            OsString::from("--port"),
            OsString::from("8787"),
            OsString::from("--token-file"),
            OsString::from("/tmp/holon.token"),
        ]
    );
    assert_eq!(serve_launch.control_token_env, None);
}

#[tokio::test]
async fn stale_template_remote_source_startup_sync_candidates_include_official_when_needed() {
    let home = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )
    .unwrap();
    let config = AgentTemplatesConfigFile::default();

    let candidates = stale_agent_template_remote_source_sync_candidates(config, db)
        .await
        .unwrap();

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0, "official");
    assert_eq!(candidates[0].1.url, "https://github.com/holon-run/holon");
}

#[tokio::test]
async fn stale_template_remote_source_startup_sync_candidates_skip_recent_and_disabled_sources() {
    let home = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )
    .unwrap();
    db.connection()
            .unwrap()
            .execute(
                "INSERT INTO agent_template_remote_source_syncs \
                 (source_id, kind, url, requested_ref, enabled, status, last_synced_at, resolved_ref, resolved_revision, catalog_json, diagnostics_json, error, created_at, updated_at) \
                 VALUES (?1, 'github', ?2, 'main', 1, 'synced', ?3, 'main', NULL, '[]', '[]', NULL, ?3, ?3)",
                (
                    "official",
                    "https://github.com/holon-run/holon",
                    chrono::Utc::now().to_rfc3339(),
                ),
            )
            .unwrap();
    let mut config = AgentTemplatesConfigFile::default();
    config.remote_sources.insert(
        "disabled".into(),
        AgentTemplateRemoteSourceConfigFile {
            url: "https://github.com/example/templates".into(),
            git_ref: Some("main".into()),
            enabled: Some(false),
            credential_profile: None,
        },
    );

    let candidates = stale_agent_template_remote_source_sync_candidates(config, db)
        .await
        .unwrap();

    assert!(candidates.is_empty());
}

#[test]
fn stale_template_remote_source_startup_sync_candidates_wait_for_blocking_worker() {
    let home = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    runtime.block_on(async move {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv();
            });
            started_rx.await.unwrap();
            let pending = stale_agent_template_remote_source_sync_candidates(
                AgentTemplatesConfigFile::default(),
                db,
            );
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("candidate inspection must wait for a blocking worker: {result:?}"),
                _ = std::future::ready(()) => {}
            }
            release_tx.send(()).unwrap();
            worker.await.unwrap();
            let candidates = pending.await.unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].0, "official");
        });
}

fn parse_agent_create_request(flags: &[&str]) -> Result<http::CreateAgentRequest> {
    let args = ["holon", "agent", "create", "worker"];
    let cli = Cli::try_parse_from(args.into_iter().chain(flags.iter().copied()))?;
    let Commands::Agent {
        command: Some(AgentCommands::Create { options, .. }),
    } = cli.command
    else {
        panic!("expected agent create command");
    };
    agent_create_request(options)
}

#[test]
fn agent_create_requires_explicit_acp_driver_for_harness_options() {
    for flag in ["--harness-profile", "--acp-role", "--acp-model"] {
        for flags in [
            vec![flag, "value"],
            vec!["--driver", "native", flag, "value"],
        ] {
            let err = parse_agent_create_request(&flags).unwrap_err();
            let usage = err.downcast_ref::<clap::Error>().unwrap();
            assert_eq!(usage.exit_code(), 2);
            assert!(usage.to_string().contains("--driver acp"));
        }
    }
    assert!(parse_agent_create_request(&["--driver", "unknown"]).is_err());
}

#[test]
fn agent_create_preserves_default_and_explicit_driver_selections() {
    for profile in ["dsh", "codex", "claude-code"] {
        let request =
            parse_agent_create_request(&["--driver", "acp", "--harness-profile", profile]).unwrap();
        assert_eq!(
            request.execution_driver.unwrap().harness_profile.as_deref(),
            Some(profile)
        );
    }
    let default = parse_agent_create_request(&["--template", "worker-template"]).unwrap();
    assert_eq!(default.template.as_deref(), Some("worker-template"));
    assert!(default.execution_driver.is_none());
    assert!(default.acp_model.is_none());

    for driver in ["native", "acp"] {
        let request = parse_agent_create_request(&["--driver", driver]).unwrap();
        let selection = request.execution_driver.unwrap();
        assert_eq!(selection.kind.as_str(), driver);
        assert!(selection.harness_profile.is_none());
        assert!(selection.role.is_none());
        assert!(request.acp_model.is_none());
    }
}

#[test]
fn agent_model_commands_use_positional_agent_id() {
    let cli = Cli::parse_from(["holon", "agent", "model", "get", "foo"]);
    let Commands::Agent {
        command:
            Some(AgentCommands::Model {
                command: AgentModelCommands::Get { agent_id },
            }),
    } = cli.command
    else {
        panic!("expected agent model get command");
    };
    assert_eq!(agent_id.as_deref(), Some("foo"));

    let cli = Cli::parse_from(["holon", "agent", "model", "set", "openai/gpt-5.1", "foo"]);
    let Commands::Agent {
        command:
            Some(AgentCommands::Model {
                command:
                    AgentModelCommands::Set {
                        model, agent_id, ..
                    },
            }),
    } = cli.command
    else {
        panic!("expected agent model set command");
    };
    assert_eq!(model, "openai/gpt-5.1");
    assert_eq!(agent_id.as_deref(), Some("foo"));

    let cli = Cli::parse_from(["holon", "agents", "list"]);
    assert!(matches!(
        cli.command,
        Commands::Agent {
            command: Some(AgentCommands::List {
                parent: None,
                supervisor: None,
                all: false,
                output: AgentOutputFormat::Auto,
            })
        }
    ));

    let cli = Cli::parse_from(["holon", "agent", "list", "--parent", "self"]);
    assert!(matches!(
        cli.command,
        Commands::Agent {
            command: Some(AgentCommands::List {
                parent: Some(parent),
                supervisor: None,
                all: false,
                output: AgentOutputFormat::Auto,
            })
        } if parent == "self"
    ));
}

pub(super) fn parse_cli(case: &str, prefix: &[&str], options: &[&str]) -> Commands {
    parse_full_cli(case, prefix, options).command
}

/// Parses the whole `Cli` so tests can observe the top-level `--json` intent.
fn parse_full_cli(case: &str, prefix: &[&str], options: &[&str]) -> Cli {
    Cli::try_parse_from(prefix.iter().chain(options).copied())
        .unwrap_or_else(|err| panic!("case={case}: {err}"))
}

pub(super) fn assert_cli_rejected(prefix: &[&str], cases: &[(&str, &[&str])]) {
    for (case, options) in cases {
        Cli::try_parse_from(prefix.iter().chain(options.iter()).copied())
            .expect_err(&format!("case={case}: unexpectedly accepted {options:?}"));
    }
}

#[test]
fn task_creation_and_lifecycle_flag_rules() {
    let prefix = &["holon", "task"];
    let parse = |case, args: &[&str]| {
        let Commands::Task { command } = parse_cli(case, prefix, args) else {
            panic!("case={case}: expected task");
        };
        command
    };
    assert!(
        matches!(parse("run", &["run", "status", "--cmd", "echo hi", "--agent", "runner"]),
            TaskCommands::Run { summary, cmd, agent, .. } if summary == "status" && cmd == "echo hi" && agent.as_deref() == Some("runner")),
        "case=run"
    );
    assert!(
        matches!(
            parse("list", &["list", "--limit", "12"]),
            TaskCommands::List {
                limit: 12,
                agent: None
            }
        ),
        "case=list"
    );
    assert!(
        matches!(parse("status", &["status", "task-1", "--agent", "runner"]), TaskCommands::Status {task_id, agent} if task_id == "task-1" && agent.as_deref() == Some("runner")),
        "case=status"
    );
    assert!(
        matches!(parse("input", &["input", "task-3", "--text", "hello"]), TaskCommands::Input {task_id, text, agent:None} if task_id == "task-3" && text == "hello"),
        "case=input"
    );
    assert!(
        matches!(parse("stop", &["stop", "task-4"]), TaskCommands::Stop {task_id, agent:None} if task_id == "task-4"),
        "case=stop"
    );
    assert_cli_rejected(
        prefix,
        &[
            ("missing cmd", &["run", "summary"]),
            ("missing run", &["summary", "--cmd", "echo hi"]),
        ],
    );
}

#[test]
fn timer_command_flag_rules() {
    let prefix = &["holon", "timer"];
    let parse = |case, args: &[&str]| parse_cli(case, prefix, args);
    let Commands::Timer {
        command: None,
        legacy,
    } = parse("legacy", &["--after-ms", "100", "--every-ms", "50"])
    else {
        panic!("case=legacy");
    };
    assert_eq!(
        (legacy.after_ms, legacy.every_ms),
        (Some(100), Some(50)),
        "case=legacy"
    );
    let Commands::Timer {
        command: Some(TimerCommands::Create { options }),
        ..
    } = parse(
        "create",
        &["create", "--after-ms", "100", "--agent", "runner"],
    )
    else {
        panic!("case=create");
    };
    assert_eq!(
        (options.after_ms, options.agent.as_deref()),
        (Some(100), Some("runner")),
        "case=create"
    );

    let Commands::Timer {
        command: Some(TimerCommands::Create { options }),
        ..
    } = parse(
        "create_aliases",
        &[
            "create",
            "--duration-ms",
            "2500",
            "--interval-ms",
            "5000",
            "--reason",
            "Re-check health gate",
            "--agent",
            "runner",
        ],
    )
    else {
        panic!("case=create_aliases");
    };
    assert_eq!(options.after_ms, Some(2500), "case=create_aliases");
    assert_eq!(options.every_ms, Some(5000), "case=create_aliases");
    assert_eq!(
        options.instruction.as_deref(),
        Some("Re-check health gate"),
        "case=create_aliases"
    );
    assert_eq!(options.summary, None, "case=create_aliases");
    assert_eq!(options.at, None, "case=create_aliases");
    assert_eq!(
        options.agent.as_deref(),
        Some("runner"),
        "case=create_aliases"
    );

    let Commands::Timer {
        command: Some(TimerCommands::Create { options }),
        ..
    } = parse(
        "create_at_utc",
        &[
            "create",
            "--at",
            "2026-12-22T15:56:00Z",
            "--reason",
            "Check deployment",
        ],
    )
    else {
        panic!("case=create_at_utc");
    };
    let expected_at = chrono::DateTime::parse_from_rfc3339("2026-12-22T15:56:00Z")
        .expect("valid test timestamp")
        .with_timezone(&chrono::Utc);
    assert_eq!(options.at, Some(expected_at), "case=create_at_utc");
    assert_eq!(
        options.instruction.as_deref(),
        Some("Check deployment"),
        "case=create_at_utc"
    );
    let now_before = expected_at - chrono::Duration::milliseconds(45_000);
    assert_eq!(
        options
            .resolve_duration_ms(now_before)
            .expect("future --at should resolve"),
        Some(45_000)
    );
    let now_sub_ms = expected_at - chrono::Duration::microseconds(500);
    assert_eq!(
        options
            .resolve_duration_ms(now_sub_ms)
            .expect("sub-ms future --at should clamp to 1ms"),
        Some(1)
    );
    for (label, now) in [
        ("equal_now", expected_at),
        ("past", expected_at + chrono::Duration::seconds(1)),
    ] {
        let err = options
            .resolve_duration_ms(now)
            .expect_err(&format!("case={label} must reject non-future --at"));
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
        assert_eq!(err.exit_code(), 2);
        assert!(
            err.to_string()
                .contains("--at timestamp must be in the future"),
            "case={label}: {err}"
        );
    }

    let Commands::Timer {
        command: Some(TimerCommands::Create { options }),
        ..
    } = parse(
        "create_at_offset",
        &["create", "--at", "2026-12-22T23:56:00+08:00"],
    )
    else {
        panic!("case=create_at_offset");
    };
    assert_eq!(options.at, Some(expected_at), "case=create_at_offset");
    assert_eq!(
        options
            .resolve_duration_ms(now_before)
            .expect("offset --at should convert to UTC"),
        Some(45_000)
    );
    let Commands::Timer {
        command: Some(TimerCommands::Edit {
            timer_id, content, ..
        }),
        ..
    } = parse(
        "edit",
        &[
            "edit",
            "timer-1",
            "--summary",
            "Take notes",
            "--clear-title",
        ],
    )
    else {
        panic!("case=edit");
    };
    assert_eq!(timer_id, "timer-1", "case=edit");
    assert_eq!(
        serde_json::to_value(content.into_patch()).expect("case=edit"),
        serde_json::json!({"instruction":"Take notes", "title":null}),
        "case=edit"
    );
    assert!(
        matches!(
            parse("list", &["list", "--limit", "10"]),
            Commands::Timer {
                command: Some(TimerCommands::List { limit: 10, .. }),
                ..
            }
        ),
        "case=list"
    );
    assert!(
        matches!(parse("cancel", &["cancel", "timer-1"]), Commands::Timer {command:Some(TimerCommands::Cancel {timer_id, ..}), ..} if timer_id == "timer-1"),
        "case=cancel"
    );
    let Commands::Timer {
        command:
            Some(TimerCommands::Get {
                timer_id,
                agent,
                output,
            }),
        ..
    } = parse(
        "get",
        &["get", "timer-1", "--agent", "runner", "--output", "json"],
    )
    else {
        panic!("case=get");
    };
    assert_eq!(timer_id, "timer-1", "case=get");
    assert_eq!(agent.as_deref(), Some("runner"), "case=get");
    assert_eq!(output, TimerOutputFormat::Json, "case=get");
    assert!(
        matches!(
            parse("get_defaults", &["get", "timer-1"]),
            Commands::Timer {
                command: Some(TimerCommands::Get {
                    output: TimerOutputFormat::Auto,
                    ..
                }),
                ..
            }
        ),
        "case=get_defaults"
    );
    assert_cli_rejected(
        prefix,
        &[
            ("empty edit", &["edit", "timer-1"]),
            (
                "set and clear",
                &[
                    "edit",
                    "timer-1",
                    "--instruction",
                    "Take notes",
                    "--clear-instruction",
                ],
            ),
            ("legacy and list", &["--after-ms", "100", "list"]),
            ("missing schedule", &["create"]),
            (
                "invalid --at format",
                &["create", "--at", "not-a-timestamp"],
            ),
            ("invalid --at date only", &["create", "--at", "2026-12-22"]),
            (
                "--at with --after-ms",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--after-ms",
                    "1000",
                ],
            ),
            (
                "--at with --duration-ms",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--duration-ms",
                    "1000",
                ],
            ),
            (
                "--at with --every-ms",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--every-ms",
                    "1000",
                ],
            ),
            (
                "--at with --interval-ms",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--interval-ms",
                    "1000",
                ],
            ),
            (
                "--at with --calendar-expression",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--calendar-expression",
                    "0 9 * * *",
                ],
            ),
            (
                "--at with --timezone",
                &[
                    "create",
                    "--at",
                    "2026-12-22T15:56:00Z",
                    "--timezone",
                    "UTC",
                ],
            ),
            (
                "--after-ms with --duration-ms",
                &["create", "--after-ms", "100", "--duration-ms", "200"],
            ),
            (
                "--every-ms with --interval-ms",
                &[
                    "create",
                    "--after-ms",
                    "100",
                    "--every-ms",
                    "100",
                    "--interval-ms",
                    "200",
                ],
            ),
            (
                "--instruction with --summary",
                &[
                    "create",
                    "--after-ms",
                    "100",
                    "--instruction",
                    "one",
                    "--summary",
                    "two",
                ],
            ),
            (
                "--instruction with --reason",
                &[
                    "create",
                    "--after-ms",
                    "100",
                    "--instruction",
                    "one",
                    "--reason",
                    "two",
                ],
            ),
            (
                "--reason with --summary",
                &[
                    "create",
                    "--after-ms",
                    "100",
                    "--reason",
                    "one",
                    "--summary",
                    "two",
                ],
            ),
            (
                "--instruction with --summary and --reason",
                &[
                    "create",
                    "--after-ms",
                    "100",
                    "--instruction",
                    "one",
                    "--summary",
                    "two",
                    "--reason",
                    "three",
                ],
            ),
            ("zero limit", &["list", "--limit", "0"]),
            (
                "invalid get output",
                &["get", "timer-1", "--output", "yaml"],
            ),
        ],
    );
}

#[test]
fn work_item_inspection_commands_parse_with_agent_options() {
    let cli = Cli::parse_from(["holon", "work-item", "list", "--agent", "runner"]);
    let Commands::WorkItem {
        command: WorkItemCommands::List { limit, agent, .. },
    } = cli.command
    else {
        panic!("expected work-item list command");
    };
    assert_eq!(limit, 50);
    assert_eq!(agent.as_deref(), Some("runner"));

    let cli = Cli::parse_from([
        "holon",
        "work-item",
        "list",
        "--limit",
        "10",
        "--agent",
        "runner",
    ]);
    let Commands::WorkItem {
        command: WorkItemCommands::List { limit, agent, .. },
    } = cli.command
    else {
        panic!("expected work-item list command");
    };
    assert_eq!(limit, 10);
    assert_eq!(agent.as_deref(), Some("runner"));

    let cli = Cli::parse_from(["holon", "work-item", "get", "work_123"]);
    let Commands::WorkItem {
        command: WorkItemCommands::Get {
            work_item_id,
            agent,
        },
    } = cli.command
    else {
        panic!("expected work-item get command");
    };
    assert_eq!(work_item_id, "work_123");
    assert_eq!(agent, None);

    assert!(Cli::try_parse_from(["holon", "work-item", "complete", "work_123"]).is_ok());
    assert!(Cli::try_parse_from([
        "holon",
        "work-item",
        "complete",
        "work_123",
        "--report",
        "completed"
    ])
    .is_ok());
    assert!(Cli::try_parse_from([
        "holon",
        "work-item",
        "complete",
        "work_123",
        "--report",
        "completed",
        "--report-file",
        "-"
    ])
    .is_err());
}

fn parse_runtime_db(
    case: &str,
    prefix: &[&str],
    options: &[&str],
) -> (RuntimeDbDebugCommands, bool) {
    let cli = parse_full_cli(case, prefix, options);
    let json = cli.json;
    let Commands::Debug {
        command: DebugCommands::RuntimeDb { command },
    } = cli.command
    else {
        panic!("case={case}: expected debug runtime-db");
    };
    (command, json)
}

#[test]
fn debug_runtime_db_agent_relations_flag_rules() {
    let prefix = &["holon", "debug", "runtime-db", "agent-relations"];
    for (case, options, expected) in [
        ("report", &["--json"][..], (false, false, 20, true)),
        (
            "apply",
            &["--apply", "--no-backup", "--diagnostic-sample-limit", "7"],
            (true, true, 7, false),
        ),
    ] {
        let (
            RuntimeDbDebugCommands::AgentRelations {
                apply,
                no_backup,
                diagnostic_sample_limit,
            },
            json,
        ) = parse_runtime_db(case, prefix, options)
        else {
            panic!("case={case}: expected agent-relations");
        };
        assert_eq!(
            (apply, no_backup, diagnostic_sample_limit, json),
            expected,
            "case={case}"
        );
    }
    assert_cli_rejected(prefix, &[("no backup without apply", &["--no-backup"])]);
}

#[test]
fn debug_runtime_db_wait_final_brief_publication_flag_rules() {
    let prefix = &[
        "holon",
        "debug",
        "runtime-db",
        "wait-final-brief-publication",
    ];
    for (case, options) in [
        ("report", &["--agent", "agent-a", "--json"][..]),
        (
            "apply",
            &[
                "--apply",
                "--plan",
                "repair.sqlite",
                "--no-backup",
                "--diagnostic-sample-limit",
                "7",
            ],
        ),
        ("resume", &["--plan", "repair.sqlite", "--resume"]),
    ] {
        let (
            RuntimeDbDebugCommands::WaitFinalBriefPublication {
                apply,
                no_backup,
                plan,
                resume,
                agent,
                diagnostic_sample_limit,
            },
            json,
        ) = parse_runtime_db(case, prefix, options)
        else {
            panic!("case={case}: expected wait-final-brief-publication");
        };
        assert_eq!(apply, options.contains(&"--apply"), "case={case}");
        assert_eq!(no_backup, options.contains(&"--no-backup"), "case={case}");
        assert_eq!(resume, options.contains(&"--resume"), "case={case}");
        assert_eq!(
            plan,
            (apply || resume).then(|| "repair.sqlite".into()),
            "case={case}"
        );
        assert_eq!(
            agent.as_deref(),
            options.contains(&"--agent").then_some("agent-a"),
            "case={case}"
        );
        assert_eq!(
            diagnostic_sample_limit,
            if apply { 7 } else { 20 },
            "case={case}"
        );
        assert_eq!(json, options.contains(&"--json"), "case={case}");
    }
    assert_cli_rejected(
        prefix,
        &[
            ("no backup without apply", &["--no-backup"]),
            ("apply without plan", &["--apply"]),
            (
                "apply with agent",
                &["--apply", "--plan", "repair.sqlite", "--agent", "agent-a"],
            ),
            ("resume without plan", &["--resume"]),
            (
                "resume with agent",
                &["--resume", "--plan", "repair.sqlite", "--agent", "agent-a"],
            ),
            (
                "apply and resume",
                &["--apply", "--resume", "--plan", "repair.sqlite"],
            ),
        ],
    );
}

#[test]
fn debug_runtime_db_turn_settlement_flag_rules() {
    let prefix = &["holon", "debug", "runtime-db", "turn-settlement"];
    for (case, options, write) in [
        (
            "report",
            &["--agent", "agent-a", "--turn", "turn-a", "--json"][..],
            false,
        ),
        (
            "apply",
            &[
                "--apply",
                "--plan",
                "turn-settlement.json",
                "--no-backup",
                "--diagnostic-sample-limit",
                "7",
            ],
            true,
        ),
    ] {
        let (
            RuntimeDbDebugCommands::TurnSettlement {
                apply,
                no_backup,
                plan,
                agent,
                turn,
                diagnostic_sample_limit,
            },
            json,
        ) = parse_runtime_db(case, prefix, options)
        else {
            panic!("case={case}: expected turn-settlement");
        };
        assert_eq!(
            (apply, no_backup, json),
            (write, write, !write),
            "case={case}"
        );
        assert_eq!(
            plan,
            write.then(|| "turn-settlement.json".into()),
            "case={case}"
        );
        assert_eq!(
            agent.as_deref(),
            (!write).then_some("agent-a"),
            "case={case}"
        );
        assert_eq!(turn.as_deref(), (!write).then_some("turn-a"), "case={case}");
        assert_eq!(
            diagnostic_sample_limit,
            if write { 7 } else { 20 },
            "case={case}"
        );
    }
    assert_cli_rejected(
        prefix,
        &[
            ("apply without plan", &["--apply"]),
            ("no backup without apply", &["--no-backup"]),
            (
                "apply with turn",
                &[
                    "--apply",
                    "--plan",
                    "turn-settlement.json",
                    "--turn",
                    "turn-a",
                ],
            ),
            (
                "apply with agent",
                &[
                    "--apply",
                    "--plan",
                    "turn-settlement.json",
                    "--agent",
                    "agent-a",
                ],
            ),
        ],
    );
}

#[test]
fn debug_scheduler_recovery_flag_rules() {
    let prefix = &["holon", "debug", "scheduler-recovery"];
    let message = "message:task-restart:task-1";
    for (case, options, expected_agent, expected_message, expected_result) in [
        (
            "agent",
            &["--agent", "pm", "--json"][..],
            Some("pm"),
            None,
            None,
        ),
        ("all", &["--all-affected", "--json"], None, None, None),
        (
            "message",
            &["--message-id", message],
            None,
            Some(message),
            None,
        ),
        (
            "rearm",
            &[
                "--agent",
                "pm",
                "--apply",
                "--rearm-task-result",
                "result-a",
            ],
            Some("pm"),
            None,
            Some("result-a"),
        ),
        ("no backup", &["--apply", "--no-backup"], None, None, None),
    ] {
        let cli = parse_full_cli(case, prefix, options);
        let json = cli.json;
        let Commands::Debug {
            command:
                DebugCommands::SchedulerRecovery {
                    agent,
                    message_id,
                    all_affected,
                    apply,
                    rearm_task_result,
                    no_backup,
                },
        } = cli.command
        else {
            panic!("case={case}: expected scheduler-recovery");
        };
        assert_eq!(agent.as_deref(), expected_agent, "case={case}");
        assert_eq!(message_id.as_deref(), expected_message, "case={case}");
        assert_eq!(rearm_task_result.as_deref(), expected_result, "case={case}");
        assert_eq!(
            all_affected,
            options.contains(&"--all-affected"),
            "case={case}"
        );
        assert_eq!(json, options.contains(&"--json"), "case={case}");
        assert_eq!(apply, options.contains(&"--apply"), "case={case}");
        assert_eq!(no_backup, options.contains(&"--no-backup"), "case={case}");
    }
    assert_cli_rejected(
        prefix,
        &[
            ("all with agent", &["--all-affected", "--agent", "pm"]),
            (
                "all with message",
                &["--all-affected", "--message-id", message],
            ),
            (
                "rearm without apply",
                &["--agent", "pm", "--rearm-task-result", "result-a"],
            ),
            (
                "rearm without agent",
                &["--apply", "--rearm-task-result", "result-a"],
            ),
            ("rearm alone", &["--rearm-task-result", "result-a"]),
            (
                "rearm with all",
                &[
                    "--agent",
                    "pm",
                    "--apply",
                    "--all-affected",
                    "--rearm-task-result",
                    "result-a",
                ],
            ),
            (
                "rearm with message",
                &[
                    "--agent",
                    "pm",
                    "--apply",
                    "--message-id",
                    message,
                    "--rearm-task-result",
                    "result-a",
                ],
            ),
            ("no backup without apply", &["--no-backup"]),
        ],
    );
}

#[test]
fn hidden_offline_scheduler_commands_skip_runtime_model_resolution() {
    for args in [
        vec!["holon", "context"],
        vec!["holon", "commands"],
        vec!["holon", "events", "tail", "--agent", "runner", "--offline"],
        vec!["holon", "debug", "scheduler-recovery"],
        vec![
            "holon",
            "debug",
            "scheduler-recovery-fixture",
            "--objective",
            "terminal before settlement",
        ],
        vec![
            "holon",
            "debug",
            "scheduler-restart-fixture",
            "--checkpoint",
            "ingress_queue_admission",
            "--objective",
            "atomic ingress admission",
        ],
    ] {
        let cli = Cli::parse_from(args);
        assert!(runtime_command_uses_config_inspection(&cli.command));
    }
}

#[test]
fn offline_event_page_reads_runtime_db_in_stable_envelope_shape() {
    let config = test_config();
    let runtime_db =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    runtime_db
        .audit_events()
        .append(
            Some("runner"),
            &AuditEvent::legacy(
                "provider_round_completed",
                serde_json::json!({ "round": 1, "input_tokens": 10 }),
            ),
        )
        .unwrap();
    runtime_db
        .audit_events()
        .append(
            Some("runner"),
            &AuditEvent::legacy("tool_executed", serde_json::json!({ "tool_name": "Read" })),
        )
        .unwrap();

    let page = offline_event_page(
        &config,
        "runner",
        None,
        None,
        1,
        holon::cli::EventPageOrderCli::Asc,
    )
    .unwrap();

    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].event_type, "provider_round_completed");
    assert_eq!(page.events[0].payload["round"], 1);
    assert_eq!(page.newest_seq, Some(page.events[0].event_seq));
    assert_eq!(page.next_after_seq, page.newest_seq);
    assert_eq!(page.next_before_seq, None);
    assert!(page.has_newer);
    assert!(!page.has_older);

    let clamped = offline_event_page(
        &config,
        "runner",
        None,
        None,
        0,
        holon::cli::EventPageOrderCli::Asc,
    )
    .unwrap();
    assert_eq!(clamped.limit, 1);
    assert_eq!(clamped.events.len(), 1);
}

#[test]
fn debug_trace_command_parses_query_modes() {
    let cli = Cli::parse_from(["holon", "debug", "trace", "trace-id", "--json"]);
    assert!(cli.json);
    let Commands::Debug {
        command: DebugCommands::Trace { trace_id, search },
    } = cli.command
    else {
        panic!("expected debug trace command");
    };
    assert_eq!(trace_id.as_deref(), Some("trace-id"));
    assert_eq!(search, None);

    let cli = Cli::parse_from(["holon", "debug", "trace", "--search", "message-id"]);
    assert!(!cli.json);
    let Commands::Debug {
        command: DebugCommands::Trace { trace_id, search },
    } = cli.command
    else {
        panic!("expected debug trace search command");
    };
    assert_eq!(trace_id, None);
    assert_eq!(search.as_deref(), Some("message-id"));

    assert!(Cli::try_parse_from([
        "holon",
        "debug",
        "trace",
        "trace-id",
        "--search",
        "message-id",
    ])
    .is_err());
}

#[test]
fn export_scheduler_fixture_writes_replay_harness_shape() {
    let config = test_config();
    let agent_id = "default";
    let host = RuntimeHost::new(config.clone()).unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    let mut work_item = holon::types::WorkItemRecord::new(
        "default",
        "fixture work",
        holon::types::WorkItemState::Open,
    );
    work_item.id = "work-1".into();
    storage.insert_work_item(&work_item).unwrap();
    let mut agent = holon::types::AgentState::new("default");
    agent.current_work_item_id = Some(work_item.id.clone());
    storage.write_agent_for_fixture(&agent).unwrap();
    work_item.revision = 2;
    storage.update_work_item_expected(&work_item, 1).unwrap();

    let output = tempfile::tempdir().unwrap();
    export_scheduler_fixture(&config, None, output.path()).unwrap();

    let agent_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output.path().join("agent.json")).unwrap())
            .unwrap();
    let expected_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output.path().join("expected.json")).unwrap())
            .unwrap();
    assert_eq!(agent_json["current_work_item_id"].as_str(), Some("work-1"));
    assert_eq!(
        expected_json["current_work_item_revision"].as_u64(),
        Some(2)
    );
    assert!(output.path().join("ledger/messages.jsonl").exists());
    assert!(output.path().join("ledger/tools.jsonl").exists());
    assert!(output.path().join("ledger/transcript.jsonl").exists());
}

#[test]
fn daemon_start_passes_inline_token_through_env_not_argv() {
    let options = ServeOptions {
        reset_serve_options: false,
        desktop_integration_if_unconfigured: false,
        access: Some(ServeAccess::Lan),
        host: Some("192.168.1.10".into()),
        listen: None,
        port: None,
        advertise: None,
        cloudflare_token_file: None,
        token: Some("secret-token".into()),
        token_file: None,
        web_dist: None,
        desktop_integration: None,
    };

    let serve_launch = serve_args_for_options(&options);
    assert_eq!(
        serve_launch.control_token_env.as_deref(),
        Some("secret-token")
    );
    let token_flag = OsString::from("--token");
    let token_value = OsString::from("secret-token");
    assert!(!serve_launch
        .args
        .iter()
        .any(|arg| arg == &token_flag || arg == &token_value));
}

fn named_tunnel_options() -> ServeOptions {
    parse_serve_options_from_args(
        &[
            "--access",
            "cloudflare",
            "--advertise",
            "https://holon.example.com",
            "--cloudflare-token-file",
            "connector.token",
            "--token",
            "holon-test-secret",
            "--port",
            "8787",
        ]
        .map(OsString::from),
    )
    .unwrap()
}

#[test]
fn cloudflare_requires_holon_auth_even_on_loopback() {
    let mut config = test_config();
    config.control_token = None;
    config.control_auth_mode = ControlAuthMode::Disabled;
    let mut options = named_tunnel_options();
    options.token = None;
    assert!(apply_serve_options(&mut config, options).is_err());
    let url = apply_serve_options(&mut config, named_tunnel_options()).unwrap();
    assert_eq!(url.as_deref(), Some("https://holon.example.com"));
    assert_eq!(config.http_addr, "127.0.0.1:8787");
    assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
}

#[test]
fn cloudflare_rejects_quick_urls_non_loopback_and_incomplete_intent() {
    for url in [
        "http://holon.example.com",
        "https://demo.trycloudflare.com",
        "https://user:secret@holon.example.com",
        "https://holon.example.com/?token=secret",
        "https://holon.example.com/#secret",
        "https://holon.example.com/path",
        "https://127.0.0.1",
        "https://[::1]",
        "https://[2001:db8::1]",
    ] {
        let mut options = named_tunnel_options();
        options.advertise = Some(url.into());
        assert!(
            apply_serve_options(&mut test_config(), options).is_err(),
            "{url}"
        );
    }
    for listen in ["0.0.0.0:8787", "[::]:8787", "127.0.0.1:0"] {
        let mut options = named_tunnel_options();
        options.port = None;
        options.listen = Some(listen.into());
        assert!(
            apply_serve_options(&mut test_config(), options).is_err(),
            "{listen}"
        );
    }
    let mut options = named_tunnel_options();
    options.cloudflare_token_file = None;
    assert!(apply_serve_options(&mut test_config(), options).is_err());
    let mut options = named_tunnel_options();
    options.advertise = None;
    assert!(apply_serve_options(&mut test_config(), options).is_err());
    let mut options = named_tunnel_options();
    options.access = Some(ServeAccess::Tunnel);
    assert!(apply_serve_options(&mut test_config(), options).is_err());
    assert!(
        parse_serve_options_from_args(&["--access", "quick-tunnel"].map(OsString::from)).is_err()
    );
}

#[test]
fn cloudflare_profile_roundtrip_restart_and_explicit_access_reset() {
    let empty = || parse_serve_options_from_args(&[]).unwrap();
    let plan = resolve_daemon_serve_plan_with_inputs(
        test_config(),
        named_tunnel_options(),
        None,
        None,
        empty(),
        None,
        false,
    )
    .unwrap();
    let path = plan.profile.cloudflare_token_file.as_ref().unwrap();
    assert!(path.is_absolute());
    assert_eq!(plan.profile.access, ServeProfileAccess::Cloudflare);
    assert!(plan
        .serve_args
        .iter()
        .any(|arg| arg == "--cloudflare-token-file"));
    let json = serde_json::to_string(&plan.profile).unwrap();
    assert!(!json.contains("holon-test-secret"));
    let profile: DaemonServeProfile = serde_json::from_str(&json).unwrap();
    let mut restart = empty();
    restart.token = Some("replacement-secret".into());
    let inherited = resolve_daemon_serve_plan_with_inputs(
        test_config(),
        restart,
        Some(&profile),
        None,
        empty(),
        None,
        false,
    )
    .unwrap();
    assert_eq!(
        inherited.profile.cloudflare_token_file,
        profile.cloudflare_token_file
    );
    assert_eq!(inherited.profile.advertise, profile.advertise);
    assert_eq!(
        inherited.config.control_auth_mode,
        ControlAuthMode::Required
    );
    let mut local = empty();
    local.access = Some(ServeAccess::Local);
    local.token = Some("replacement-secret".into());
    let local = resolve_daemon_serve_plan_with_inputs(
        test_config(),
        local,
        Some(&profile),
        None,
        empty(),
        None,
        false,
    )
    .unwrap();
    assert!(local.profile.cloudflare_token_file.is_none());
    assert!(local.profile.advertise.is_none());
    assert!(!local
        .serve_args
        .iter()
        .any(|arg| arg == "--cloudflare-token-file"));
}

#[test]
fn serve_profile_recorded_token_file_survives_child_token_environment() {
    let home = tempfile::tempdir().unwrap();
    let token_path = home.path().join("control-token");
    fs::write(&token_path, "recorded-file-token").unwrap();
    let config = test_config();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec!["--token-file", token_path.to_str().unwrap()],
        true,
    );
    let recorded = resolve_recorded_daemon_serve_plan(&config, &metadata).unwrap();
    assert_eq!(
        recorded.profile.authentication,
        ServeProfileAuthentication::TokenFile { path: token_path }
    );
    assert_eq!(
        recorded.config.control_token.as_deref(),
        Some("recorded-file-token")
    );
}

/// PID of a live process that is not this one (#4468).
///
/// Run-file fixtures that must look like a running daemon cannot use
/// `std::process::id()`: the daemon treats a recorded pid equal to its own
/// as stale residue. The test process's parent stays alive for the whole
/// run and is always a different process.
#[cfg(unix)]
fn live_foreign_pid() -> u32 {
    let pid = std::os::unix::process::parent_id();
    assert_ne!(pid, std::process::id());
    pid
}

#[cfg(unix)]
#[tokio::test]
async fn serve_profile_running_legacy_start_compares_effective_options() {
    for recorded_args in [vec![], vec!["--listen", "127.0.0.1:9"], vec!["--port", "9"]] {
        let home = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.home_dir = home.path().to_path_buf();
        config.data_dir = config.home_dir.clone();
        config.socket_path = config.home_dir.join("run/holon.sock");
        config.http_addr = "127.0.0.1:9".into();
        config.control_token = None;
        let mut metadata = runtime_metadata_with_serve_args(&config, recorded_args, false);
        metadata.pid = live_foreign_pid();
        let initial = resolve_recorded_daemon_serve_plan(&config, &metadata).unwrap();
        metadata.config_fingerprint = holon::daemon::config_fingerprint(&initial.config).unwrap();
        let paths = holon::daemon::daemon_paths(&config);
        fs::create_dir_all(config.run_dir()).unwrap();
        fs::write(&paths.metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert!(!holon::daemon::serve_profile_path(&config).exists());

        let start = |explicit: &[OsString]| {
            let options = parse_serve_options_from_args(explicit).unwrap();
            let input_config = config.clone();
            daemon_launch_with_profile(
                &config,
                false,
                false,
                None,
                move |profile, metadata| {
                    resolve_daemon_serve_plan_with_inputs(
                        input_config,
                        options,
                        profile,
                        metadata,
                        parse_serve_options_from_args(&[])?,
                        None,
                        false,
                    )
                },
                resolve_recorded_daemon_serve_plan,
            )
        };
        let result = start(&[]).await.unwrap();
        assert!(!result.process_created);
        assert_eq!(result.status.pid, Some(metadata.pid));
        assert_eq!(
            holon::daemon::load_serve_profile(&config).unwrap(),
            Some(initial.profile)
        );
        let result = start(&["--listen".into(), "127.0.0.1:9".into()])
            .await
            .unwrap();
        assert!(!result.process_created);
        assert_eq!(result.status.pid, Some(metadata.pid));
        let accepted = holon::daemon::load_serve_profile(&config).unwrap();
        let error = start(&["--advertise".into(), "http://127.0.0.1:9999".into()])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("different serve options"));
        assert_eq!(
            holon::daemon::load_serve_profile(&config).unwrap(),
            accepted
        );
    }
}

fn runtime_metadata_with_serve_args(
    config: &AppConfig,
    args: Vec<&str>,
    control_token_env_configured: bool,
) -> holon::daemon::RuntimeServiceMetadata {
    holon::daemon::RuntimeServiceMetadata {
        pid: 123,
        home_dir: config.home_dir.clone(),
        socket_path: config.socket_path.clone(),
        http_addr: config.http_addr.clone(),
        started_at: chrono::Utc::now(),
        log_target: None,
        config_fingerprint: "test-fingerprint".into(),
        product_version: env!("HOLON_VERSION").into(),
        control_protocol_version: holon::daemon::DAEMON_CONTROL_PROTOCOL_VERSION,
        lifecycle_owner: holon::daemon::DaemonLifecycleOwner::Standalone,
        executable_path: std::env::current_exe().unwrap(),
        serve_args: args.into_iter().map(String::from).collect(),
        control_token_env_configured,
    }
}

#[test]
fn daemon_restart_authentication_only_preserves_network_and_desktop_options() {
    let mut config = test_config();
    config.control_token = None;
    let token_file = config.home_dir.join("control.token");
    fs::write(&token_file, "file-secret").unwrap();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--listen",
            "0.0.0.0:8787",
            "--advertise",
            "https://custom.example.test",
            "--desktop-integration=false",
        ],
        false,
    );
    let launch = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: None,
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: Some(token_file.clone()),
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap();

    assert_eq!(config.http_addr, "0.0.0.0:8787");
    assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
    assert_eq!(config.control_token.as_deref(), Some("file-secret"));
    assert_eq!(
        launch.args,
        vec![
            OsString::from("--access"),
            OsString::from("lan"),
            OsString::from("--host"),
            OsString::from("192.168.1.10"),
            OsString::from("--listen"),
            OsString::from("0.0.0.0:8787"),
            OsString::from("--advertise"),
            OsString::from("https://custom.example.test"),
            OsString::from("--token-file"),
            token_file.into_os_string(),
            OsString::from("--desktop-integration=false"),
        ]
    );
    assert_eq!(launch.control_token_env.as_deref(), Some("file-secret"));
}

#[test]
fn daemon_restart_inherits_recorded_start_options_and_overrides_explicit_flags() {
    let mut config = test_config();
    config.control_token = None;
    let token_file = config.home_dir.join("control.token");
    fs::write(&token_file, "file-secret").unwrap();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--port",
            "8787",
            "--advertise",
            "http://old.example.test:8787",
            "--token-file",
            token_file.to_str().unwrap(),
        ],
        false,
    );

    let launch = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: Some("192.168.1.11".into()),
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap();

    assert_eq!(config.http_addr, "192.168.1.11:8787");
    assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
    assert_eq!(config.control_token.as_deref(), Some("file-secret"));
    assert_eq!(
        launch.args,
        vec![
            OsString::from("--access"),
            OsString::from("lan"),
            OsString::from("--host"),
            OsString::from("192.168.1.11"),
            OsString::from("--port"),
            OsString::from("8787"),
            OsString::from("--advertise"),
            OsString::from("http://192.168.1.11:8787"),
            OsString::from("--token-file"),
            token_file.as_os_str().to_os_string(),
            OsString::from("--desktop-integration=false"),
        ]
    );
    assert_eq!(launch.control_token_env.as_deref(), Some("file-secret"));
    assert!(!launch
        .args
        .iter()
        .any(|arg| arg == "http://old.example.test:8787"));
}

#[test]
fn daemon_restart_explicit_access_clears_inherited_advertise_url() {
    let mut config = test_config();
    config.control_token = None;
    let token_file = config.home_dir.join("control.token");
    fs::write(&token_file, "file-secret").unwrap();
    let old_url = "http://old.example.test:8787";
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--port",
            "8787",
            "--advertise",
            old_url,
            "--token-file",
            token_file.to_str().unwrap(),
        ],
        false,
    );
    for access in [ServeAccess::Local, ServeAccess::Tunnel] {
        let case = format!("{access:?}");
        let mut config = config.clone();
        let request = ServeOptions {
            access: Some(access),
            ..parse_serve_options_from_args(&[]).expect(&format!("case={case}"))
        };
        let launch = restart_serve_launch_options(&mut config, request, Some(&metadata))
            .unwrap_or_else(|err| panic!("case={case}: {err}"));
        assert_eq!(config.http_addr, "127.0.0.1:8787", "case={case}");
        assert_ne!(config.callback_base_url, old_url, "case={case}");
        assert_eq!(
            config.control_token.as_deref(),
            Some("file-secret"),
            "case={case}"
        );
        assert!(
            !launch
                .args
                .iter()
                .any(|arg| arg == "--advertise" || arg == old_url),
            "case={case}"
        );
    }
}

#[test]
fn daemon_restart_listen_and_port_override_their_inherited_counterpart() {
    let mut config = test_config();
    let token_file = config.home_dir.join("control.token");
    fs::write(&token_file, "file-secret").unwrap();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--port",
            "8787",
            "--token-file",
            token_file.to_str().unwrap(),
        ],
        false,
    );

    let launch = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: None,
            listen: Some("0.0.0.0:8989".into()),
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap();

    assert_eq!(config.http_addr, "0.0.0.0:8989");
    assert!(launch.args.iter().any(|arg| arg == "--listen"));
    assert!(launch.args.iter().any(|arg| arg == "0.0.0.0:8989"));
    assert!(!launch.args.iter().any(|arg| arg == "--port"));

    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--listen",
            "0.0.0.0:7878",
            "--token-file",
            token_file.to_str().unwrap(),
        ],
        false,
    );

    let launch = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: None,
            listen: None,
            port: Some(8989),
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap();

    assert_eq!(config.http_addr, "192.168.1.10:8989");
    assert!(launch.args.iter().any(|arg| arg == "--port"));
    assert!(launch.args.iter().any(|arg| arg == "8989"));
    assert!(!launch.args.iter().any(|arg| arg == "--listen"));
}

#[test]
fn daemon_restart_inline_token_overrides_inherited_token_file_without_argv_secret() {
    let mut config = test_config();
    config.control_token = None;
    let token_file = config.home_dir.join("control.token");
    fs::write(&token_file, "file-secret").unwrap();
    let metadata = runtime_metadata_with_serve_args(
        &config,
        vec![
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--token-file",
            token_file.to_str().unwrap(),
        ],
        false,
    );

    let launch = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: None,
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: Some("restart-secret".into()),
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap();

    assert_eq!(config.control_token.as_deref(), Some("restart-secret"));
    assert_eq!(launch.control_token_env.as_deref(), Some("restart-secret"));
    assert!(!launch
        .args
        .iter()
        .any(|arg| arg == "--token-file" || arg == token_file.as_os_str()));
    assert!(!launch.args.iter().any(|arg| arg == "restart-secret"));
}

#[test]
fn daemon_restart_requires_new_token_when_previous_inline_token_was_not_persisted() {
    let mut config = test_config();
    config.control_token = None;
    let metadata = runtime_metadata_with_serve_args(&config, vec!["--access", "local"], true);

    let error = restart_serve_launch_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: None,
            host: None,
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
        Some(&metadata),
    )
    .unwrap_err();

    assert!(error
        .to_string()
        .contains("saved daemon authentication requires"));
}

#[test]
fn skills_install_only_absolutizes_existing_directories() {
    use holon::types::{SkillInstallKind, SkillInstallMode};
    let dir = tempfile::tempdir().unwrap();
    let skill_dir = dir.path().join("skills/demo");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(skill_dir.join("SKILL.md"), "# Demo").unwrap();
    fs::write(dir.path().join("ghx"), "not a skill directory").unwrap();
    for (case, input, copy, expected) in [
        (
            "directory",
            "skills/demo",
            false,
            SkillInstallKind::Local {
                path: skill_dir,
                mode: SkillInstallMode::Linked,
            },
        ),
        (
            "unresolved",
            "missing",
            true,
            SkillInstallKind::Named {
                name: "missing".into(),
                mode: SkillInstallMode::Copied,
            },
        ),
        (
            "file",
            "ghx",
            false,
            SkillInstallKind::Named {
                name: "ghx".into(),
                mode: SkillInstallMode::Linked,
            },
        ),
    ] {
        let kind = build_skill_install_kind_from_cwd(input, copy, dir.path())
            .unwrap_or_else(|err| panic!("case={case}: {err}"));
        assert_eq!(kind, expected, "case={case}");
    }
}

#[test]
fn template_detail_path_encodes_the_catalog_id_as_one_segment() {
    assert_eq!(
        template_detail_path("user_global:code-reviewer").unwrap(),
        "/templates/catalog/user_global:code-reviewer"
    );
    assert_eq!(
        template_detail_path("remote:official/worker").unwrap(),
        "/templates/catalog/remote:official%2Fworker"
    );
    assert_eq!(
        template_detail_path("weird id?").unwrap(),
        "/templates/catalog/weird%20id%3F"
    );
}

#[test]
fn unspecified_listen_accepts_explicit_advertise_url() {
    let mut config = test_config();
    let advertise = apply_serve_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: Some(ServeAccess::Lan),
            host: None,
            listen: Some("0.0.0.0:7878".into()),
            port: None,
            advertise: Some("http://lab.example.test:7878".into()),
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
    )
    .unwrap();

    assert_eq!(config.http_addr, "0.0.0.0:7878");
    assert_eq!(advertise.as_deref(), Some("http://lab.example.test:7878"));
    assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
    assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
}

#[test]
fn callback_base_url_is_normalized_when_validated() {
    let mut config = test_config();
    config.callback_base_url = "http://lab.example.test:7878/#fragment".into();

    let advertise = apply_serve_options(
        &mut config,
        ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: Some(ServeAccess::Local),
            host: None,
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: None,
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        },
    )
    .unwrap();

    assert_eq!(advertise, None);
    // Without HOLON_CALLBACK_BASE_URL, callback_base_url is always derived
    // from the listen port as localhost, ignoring any prior value.
    assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
}

#[test]
fn latency_diagnostics_groups_turn_phase_events() {
    let at = |secs: i64| {
        chrono::DateTime::parse_from_rfc3339(&format!("2026-05-07T00:00:{secs:02}Z"))
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let event = |kind: &str, created_at, data| AuditEvent {
        id: holon::ids::audit_event_id(),
        event_seq: 0,
        event_log_epoch: String::new(),
        created_at,
        kind: kind.into(),
        contract_version: holon::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
        payload_schema: holon::runtime_event::LEGACY_PAYLOAD_SCHEMA.into(),
        payload_schema_version: 1,
        data,
    };
    let events = vec![
        event(
            "message_admitted",
            at(0),
            serde_json::json!({ "message_id": "msg-1" }),
        ),
        event(
            "message_processing_started",
            at(2),
            serde_json::json!({ "id": "msg-1" }),
        ),
        event(
            "turn_started",
            at(2),
            serde_json::json!({
                "turn_index": 42,
                "message_id": "msg-1",
                "run_id": "run-1",
            }),
        ),
        event(
            "turn_context_built",
            at(3),
            serde_json::json!({ "turn_index": 42, "duration_ms": 100 }),
        ),
        event(
            "provider_round_completed",
            at(4),
            serde_json::json!({
                "turn_index": 42,
                "round": 1,
                "context_build_ms": 20,
                "provider_round_ms": 300,
                "input_tokens": 10,
                "output_tokens": 5,
                "provider_attempt_timeline": {
                    "winning_model_ref": "anthropic/claude-sonnet-4-6",
                    "attempts": [{
                        "provider": "anthropic",
                        "model_ref": "anthropic/claude-sonnet-4-6",
                        "outcome": "succeeded"
                    }]
                }
            }),
        ),
        event(
            "tool_executed",
            at(5),
            serde_json::json!({
                "turn_index": 42,
                "tool_name": "ExecCommand",
                "duration_ms": 400,
                "summary": "ok"
            }),
        ),
        event(
            "turn_terminal",
            at(6),
            serde_json::json!({
                "turn_index": 42,
                "kind": "completed",
                "duration_ms": 1000
            }),
        ),
    ];

    let diagnostics = build_latency_diagnostics(&events, 10);

    assert_eq!(diagnostics.len(), 1);
    let turn = &diagnostics[0];
    assert_eq!(turn.turn_index, 42);
    assert_eq!(turn.queue_wait_ms, Some(2000));
    assert_eq!(turn.context_build_ms, 120);
    assert_eq!(turn.provider_context_build_ms, 20);
    assert_eq!(turn.provider_round_ms, 300);
    assert_eq!(turn.tool_execution_ms, 400);
    assert_eq!(turn.total_ms, Some(1000));
    assert_eq!(turn.runtime_cleanup_ms(), Some(280));
    assert_eq!(
        turn.provider_rounds[0].provider.as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        turn.provider_rounds[0].model_ref.as_deref(),
        Some("anthropic/claude-sonnet-4-6")
    );
}

#[test]
fn workspace_list_requires_an_explicit_view_without_a_caller() {
    let error = workspace_list_view(None, false, None).unwrap_err();
    assert!(error.to_string().contains("choose --agent <ID> or --all"));
    assert!(matches!(
        workspace_list_view(None, false, Some("a")).unwrap(),
        WorkspaceListView::Caller
    ));
    assert!(matches!(
        workspace_list_view(Some("b"), false, Some("a")).unwrap(),
        WorkspaceListView::Agent("b")
    ));
    assert!(matches!(
        workspace_list_view(None, true, None).unwrap(),
        WorkspaceListView::All
    ));
}
