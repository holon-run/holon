use super::*;

#[test]
fn antigravity_launch_maps_flags() {
    let spec = crate::antigravity::profile();
    let request = LaunchRequest {
        workspace_dir: "/work/repo".into(),
        additional_directories: vec!["/work/extra".into()],
        sandbox: SandboxMode::WorkspaceWrite,
        agent: Some("reviewer".into()),
        log_file: Some("/tmp/agy.log".into()),
        disable_telemetry: true,
        dangerously_skip_permissions: false,
    };
    let command = spec.build_launch(&request);
    assert_eq!(command.program, "agy");
    assert_eq!(
        command.args,
        vec![
            "acp",
            "--add-dir",
            "/work/extra",
            "--sandbox",
            "--agent",
            "reviewer",
            "--log-file",
            "/tmp/agy.log",
            "--disable-telemetry",
        ]
    );
}

#[test]
fn full_access_sandbox_adds_no_flag() {
    let spec = crate::antigravity::profile();
    let request = LaunchRequest {
        workspace_dir: "/work/repo".into(),
        sandbox: SandboxMode::FullAccess,
        ..LaunchRequest::default()
    };
    assert_eq!(spec.build_launch(&request).args, vec!["acp"]);
}

#[test]
fn permission_bypass_flag_requires_an_explicit_request_and_declared_flag() {
    let spec = crate::antigravity::profile();
    let disabled = LaunchRequest {
        workspace_dir: "/work/repo".into(),
        ..LaunchRequest::default()
    };
    assert!(!spec
        .build_launch(&disabled)
        .args
        .iter()
        .any(|arg| arg.contains("dangerously-skip-permissions")));

    let enabled = LaunchRequest {
        workspace_dir: "/work/repo".into(),
        dangerously_skip_permissions: true,
        ..LaunchRequest::default()
    };
    assert!(spec
        .build_launch(&enabled)
        .args
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions"));

    // A profile that does not declare the flag never receives it, even
    // when the launch request asks for it.
    let undeclared = AcpHarnessSpec {
        policy: HarnessPolicy::SingleRoot,
        name: "plain".into(),
        program: "plain-harness".into(),
        default_args: Vec::new(),
        additional_dir_arg: None,
        sandbox_args: BTreeMap::new(),
        agent_arg: None,
        log_file_arg: None,
        disable_telemetry_arg: None,
        dangerously_skip_permissions_arg: None,
        session_option_keys: SessionOptionKeysMap::default(),
        env_allowlist: Vec::new(),
        api_key_env: Vec::new(),
        auth_methods: Vec::new(),
        auth_help: None,
        default_session_options: SessionOptions::default(),
    };
    assert_eq!(undeclared.build_launch(&enabled).args, Vec::<String>::new());

    // Suppressing telemetry on a profile that declares no telemetry flag
    // leaves the launch unchanged: the request may not invent a flag.
    let suppress_telemetry = LaunchRequest {
        workspace_dir: "/work/repo".into(),
        disable_telemetry: true,
        ..LaunchRequest::default()
    };
    assert!(undeclared.build_launch(&suppress_telemetry).args.is_empty());
}

#[test]
fn filters_environment_to_allowlist_and_api_keys() {
    let spec = crate::antigravity::profile();
    let source: BTreeMap<String, String> = [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/dev"),
        ("SECRET_TOKEN", "nope"),
        ("GEMINI_API_KEY", "key"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    let filtered = spec.filter_env(&source);
    assert!(filtered.contains_key("PATH"));
    assert!(filtered.contains_key("GEMINI_API_KEY"));
    assert!(!filtered.contains_key("SECRET_TOKEN"));
}

#[test]
fn maps_session_options_through_profile_keys() {
    let spec = crate::antigravity::profile();
    let options = SessionOptions {
        model: Some("gemini-pro".into()),
        thinking_level: Some(ThinkingLevel::High),
        mode: Some("plan".into()),
    };
    let meta = spec.session_meta(&options);
    assert_eq!(meta["model"], serde_json::json!("gemini-pro"));
    assert_eq!(meta["_meta.thinkingLevel"], serde_json::json!("High"));
    assert_eq!(meta["_meta.mode"], serde_json::json!("plan"));
}

#[test]
fn registry_resolves_profiles_and_reports_unknown() {
    let registry = AcpHarnessRegistry::with_builtin_profiles();
    assert!(registry.get("antigravity").is_some());
    assert_eq!(
        registry.names().collect::<Vec<_>>(),
        vec!["antigravity", "claude-code", "codex", "dsh"]
    );
    assert!(matches!(
        registry.require("missing"),
        Err(AcpError::UnknownHarness { .. })
    ));
}
