use super::*;
use std::fs;

const PROFILES: [&str; 3] = ["dsh", "codex", "claude-code"];

#[tokio::test]
#[ignore = "uses a trusted external CLI and may incur charges"]
async fn builtin_profile_live_smoke() -> Result<()> {
    let profile = std::env::var("HOLON_TEST_ACP_PROFILE")?;
    assert!(PROFILES.contains(&profile.as_str()));
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let exec = execution(workspace.path(), true);
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        for token in ["FIRST", "SECOND"] {
            let prompt = format!("Do not use tools. Reply with exactly {token}.");
            let text = run(&runtime, &exec, &profile, &prompt, CancellationToken::new()).await?;
            assert_eq!(text.trim(), token);
            eprintln!("{profile}: {token}");
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;
    runtime.retire_acp_session("smoke").await;
    eprintln!("{profile}: retirement completed");
    result?
}

fn binding(name: &str) -> AcpDriverBinding {
    AcpDriverBinding {
        profile: name.into(),
        role: None,
    }
}

async fn run(
    runtime: &RuntimeHandle,
    exec: &EffectiveExecution,
    profile: &str,
    message: &str,
    cancel: CancellationToken,
) -> Result<String> {
    let turn = AcpTurnMetadata::resolve(
        Some("turn-acp-profile"),
        0,
        None,
        None,
        None,
        crate::types::AuthorityClass::OperatorInstruction,
    )?;
    let result = runtime
        .run_acp_turn(
            &runtime.agent_id().await?,
            message,
            &[],
            exec,
            &binding(profile),
            &turn,
            cancel,
        )
        .await?;
    Ok(result.text)
}

fn setup(runtime: &RuntimeHandle, root: &std::path::Path, profile: &str) {
    let script = root.join("peer.py");
    fs::write(&script, include_str!("builtin_profile_peer.py")).unwrap();
    let mut config = crate::config::AcpConfigFile::default();
    let mut env = BTreeMap::from([("HOME".to_string(), root.display().to_string())]);
    match profile {
        "codex" => {
            env.insert("CODEX_PATH".into(), "/fixture/codex".into());
        }
        "claude-code" => {
            env.insert("CLAUDE_CODE_EXECUTABLE".into(), "/fixture/claude".into());
        }
        _ => {}
    }
    config.profiles.insert(
        profile.into(),
        crate::config::AcpHarnessProfileConfigFile {
            program: Some("python3".into()),
            args: Some(vec![script.display().to_string(), profile.into()]),
            env: Some(env),
            model: Some("second".into()),
            thinking_level: Some("high".into()),
            ..Default::default()
        },
    );
    runtime.set_acp_config_for_test(config);
}

#[tokio::test]
async fn builtin_profiles_accept_only_the_active_execution_root() -> Result<()> {
    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    let scope = crate::system::ExecutionScopeKind::AgentTurn;
    let home = runtime.effective_execution(scope).await?;
    let home_id = crate::types::agent_home_workspace_id(&host.config().default_agent_id);
    assert_eq!(home.workspace.workspace_id(), Some(home_id.as_str()));
    assert_eq!(home.attached_workspaces, [(home_id, runtime.agent_home())]);

    // Same path, different workspace ID.
    let other = execution(&runtime.agent_home(), true);
    let other_workspace = runtime
        .effective_execution_for_workspace(scope, other.workspace)
        .await?;
    // Same workspace ID, distinct worktree and attached canonical root.
    let project = tempdir()?;
    let root = project.path().to_path_buf();
    let view = runtime.workspace_view_for_root(root.clone(), root.clone(), Some(root.clone()))?;
    let worktree = runtime
        .effective_execution_for_workspace(scope, view)
        .await?;

    runtime
        .attach_workspace(&host.ensure_workspace_entry(root)?)
        .await?;
    let attached = runtime.effective_execution(scope).await?;
    assert_eq!(attached.attached_workspaces.len(), 2);

    let config = crate::config::AcpConfigFile::default();
    let handshake = holon_acp::Handshake::default();
    for name in PROFILES {
        let binding = binding(name);
        let resolved = resolve_profile(&config, &binding, &home)?;
        assert!(
            execution_binding(&home, resolved.spec.policy).1.is_empty(),
            "{name}: active workspace must not appear in execution_binding additional_dirs"
        );
        let (request, _) = launch_request(&resolved, &home)?;
        assert!(
            request.additional_directories.is_empty(),
            "{name}: active workspace must not appear in launch_request additional_directories"
        );
        for (kind, serialized) in [
            (
                "session/new",
                serde_json::to_value(session_new_params(&home, &resolved, &handshake))?,
            ),
            (
                "session/load",
                serde_json::to_value(session_load_params("s", &home, &resolved))?,
            ),
            (
                "session/resume",
                serde_json::to_value(session_resume_params("s", &home, &resolved))?,
            ),
        ] {
            assert!(
                serialized.get("additionalDirectories").is_none(),
                "{name}: {kind} must omit additionalDirectories for active workspace only: {serialized}"
            );
        }
        for exec in [&attached, &other_workspace, &worktree] {
            let err = resolve_profile(&config, &binding, exec)
                .err()
                .expect("additional workspace or root must be rejected");
            assert_eq!(
                err.to_string(),
                format!("ACP profile `{name}` requires a single execution root; remove additional workspaces")
            );
            assert!(
                !execution_binding(exec, resolved.spec.policy).1.is_empty(),
                "{name}: mismatched workspace ID, worktree, or second workspace must not be excluded"
            );
        }
    }
    let legacy_home = resolve_profile(&config, &binding("antigravity"), &home)?;
    let expected_home_dir = vec![runtime.agent_home().to_string_lossy().into_owned()];
    assert_eq!(
        execution_binding(&home, legacy_home.spec.policy).1,
        expected_home_dir
    );
    assert_eq!(
        launch_request(&legacy_home, &home)?
            .0
            .additional_directories,
        expected_home_dir
    );
    assert_eq!(
        serde_json::to_value(session_new_params(&home, &legacy_home, &handshake))?
            ["additionalDirectories"],
        serde_json::json!(expected_home_dir)
    );
    let legacy_attached = resolve_profile(&config, &binding("antigravity"), &attached)?;
    assert_eq!(
        execution_binding(&attached, legacy_attached.spec.policy)
            .1
            .len(),
        2
    );
    assert_eq!(
        launch_request(&legacy_attached, &attached)?
            .0
            .additional_directories
            .len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn builtin_profiles_real_agent_execution_omits_active_workspace_from_session_wire(
) -> Result<()> {
    for profile in PROFILES {
        let (_home, _host, runtime) =
            crate::runtime::http_test_support::host_backed_test_runtime().await;
        let root = runtime.agent_home();
        let exec = runtime
            .effective_execution(crate::system::ExecutionScopeKind::AgentTurn)
            .await?;
        assert_eq!(exec.attached_workspaces.len(), 1);
        setup(&runtime, &root, profile);
        for msg in ["first", "second", "after idle"] {
            if msg == "after idle" {
                runtime.retire_acp_session("idle").await;
            }
            assert_eq!(
                run(&runtime, &exec, profile, msg, CancellationToken::new()).await?,
                "answer"
            );
        }
        runtime.retire_acp_session("test").await;
        let log = fs::read_to_string(root.join("wire"))?;
        assert_eq!(log.matches("session/new").count(), 1);
        assert_eq!(log.matches("session/load").count(), 1);
        assert_eq!(log.matches("session/prompt").count(), 3);
    }
    Ok(())
}

#[test]
fn builtin_profiles_enforce_boundaries_and_filter_credentials() {
    let dir = tempdir().unwrap();
    let env = [
        "GEMINI_API_KEY",
        "DEEPSEEK_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GH_TOKEN",
    ]
    .into_iter()
    .map(|name| (name.into(), "dummy".into()))
    .collect();
    for (name, program, key) in [
        ("dsh", "dsh", "DEEPSEEK_API_KEY"),
        ("codex", "codex-acp", "OPENAI_API_KEY"),
        ("claude-code", "claude-agent-acp", "ANTHROPIC_API_KEY"),
    ] {
        let binding = binding(name);
        let mut config = crate::config::AcpConfigFile::default();
        let resolve = |config: &_, writable| {
            resolve_profile_with_host_env(config, &binding, &execution(dir.path(), writable), &env)
        };
        let profile = resolve(&config, true).unwrap();
        assert_eq!(profile.spec.program, program);
        assert_eq!(profile.host_env.keys().collect::<Vec<_>>(), [key]);
        assert_eq!(profile.sandbox, SandboxMode::WorkspaceWrite);
        assert!(!profile.dangerously_skip_permissions);
        assert_eq!(resolve(&config, false).is_ok(), name == "codex");
        config.profiles.entry(name.into()).or_default().sandbox = Some("full_access".into());
        assert!(resolve(&config, true).is_err());
        let error = acp_client_error_with_stderr(
            name,
            "initialize",
            AcpError::AuthenticationRequired {
                message: "private".into(),
                auth_methods: vec!["gemini-api-key".into()],
            },
            Some("private".into()),
        )
        .to_string();
        assert!(
            error.contains(name) && !error.contains("private") && !error.contains("gemini"),
            "{name}: {error}"
        );
    }
}

#[test]
fn builtin_profiles_format_non_auth_errors_without_auth_help() {
    let registry = holon_acp::AcpHarnessRegistry::with_builtin_profiles();
    let invalid_params_data = serde_json::json!({
        "_errors": [],
        "mcpServers": { "_errors": ["Required value is missing"] },
    });

    for name in PROFILES {
        let spec = registry.get(name).expect("builtin profile spec");
        let auth_help = spec.auth_help.as_deref().expect("builtin auth_help");

        // Non-auth RPC error (e.g. -32602 Invalid params) preserves code + sanitized message,
        // drops raw `data` and stderr, and omits credential guidance.
        let rpc_error = acp_client_error_with_stderr(
            name,
            "ACP session/new failed",
            AcpError::from_rpc(
                holon_acp::RpcError {
                    code: -32602,
                    message: "Invalid params".into(),
                    data: Some(invalid_params_data.clone()),
                },
                None,
            ),
            Some("Authorization: Bearer stderr-secret".into()),
        );
        let rpc_desc = crate::runtime_error::describe_runtime_error(&rpc_error);
        let expected_compat = format!("check `{}` and CLI compatibility (ACP v1)", spec.program);
        for rendered in [rpc_error.to_string(), rpc_desc.operator_message.clone()] {
            assert!(
                rendered.contains("RPC error -32602: Invalid params"),
                "{name}: expected code and message: {rendered}"
            );
            assert!(
                rendered.contains(&expected_compat),
                "{name}: expected compatibility hint: {rendered}"
            );
            assert!(
                !rendered.contains(auth_help)
                    && !rendered.contains("configure ")
                    && !rendered.contains("sign in"),
                "{name}: non-auth RPC error must not include auth help: {rendered}"
            );
            assert!(
                !rendered.contains("mcpServers")
                    && !rendered.contains("Required value is missing")
                    && !rendered.contains("stderr-secret"),
                "{name}: raw RPC data and stderr must not leak: {rendered}"
            );
        }
        assert_ne!(rpc_desc.code, "auth_error");

        // Sensitive text in RPC message (including builtin credential env assignments
        // such as `CLAUDE_CODE_OAUTH_TOKEN=...` and standalone credential CLI flags
        // such as `--password` / `--token` with space-separated values) and `data`
        // is redacted/dropped.
        let mut sensitive_messages = vec![
            (
                "Authorization: Bearer rpc-secret-token".to_string(),
                "rpc-secret-token",
            ),
            (
                "Invalid option CLAUDE_CODE_OAUTH_TOKEN=example-private-value".to_string(),
                "example-private-value",
            ),
            (
                "Invalid option CLAUDE_CODE_OAUTH_TOKEN example-private-value".to_string(),
                "example-private-value",
            ),
            (
                "Invalid option --password example-private-value".to_string(),
                "example-private-value",
            ),
            (
                "Invalid option --token example-private-value".to_string(),
                "example-private-value",
            ),
            (
                "Invalid option password = example-private-value".to_string(),
                "example-private-value",
            ),
            (
                "Invalid option --api-key example-private-value".to_string(),
                "example-private-value",
            ),
        ];
        for env_name in &spec.api_key_env {
            sensitive_messages.push((
                format!("Invalid option {env_name}=example-private-value"),
                "example-private-value",
            ));
        }
        for (message, secret) in sensitive_messages {
            let sensitive_rpc = acp_client_error_with_stderr(
                name,
                "ACP session/new failed",
                AcpError::Rpc {
                    code: -32602,
                    message,
                    data: Some(serde_json::json!({ "secret": "data-secret-token" })),
                },
                None,
            );
            let sensitive_desc = crate::runtime_error::describe_runtime_error(&sensitive_rpc);
            for rendered in [
                sensitive_rpc.to_string(),
                sensitive_desc.operator_message.clone(),
            ] {
                assert!(
                    rendered.contains("RPC error -32602: <redacted-sensitive-error-context>"),
                    "{name}: expected redacted RPC message: {rendered}"
                );
                assert!(
                    !rendered.contains(secret)
                        && !rendered.contains("CLAUDE_CODE_OAUTH_TOKEN")
                        && !rendered.contains("data-secret-token")
                        && !rendered.contains(auth_help),
                    "{name}: sensitive RPC content or auth help leaked: {rendered}"
                );
            }
        }

        // Oversized RPC message is bounded so the full operator message stays within budget
        // and preserves the trailing compatibility hint.
        let oversized_rpc = acp_client_error_with_stderr(
            name,
            "ACP session/prompt failed; outcome uncertain, do not automatically retry",
            AcpError::Rpc {
                code: -32602,
                message: format!("Invalid params: {}", "x".repeat(600)),
                data: None,
            },
            None,
        );
        let oversized_desc = crate::runtime_error::describe_runtime_error(&oversized_rpc);
        assert!(
            oversized_desc.operator_message.chars().count() <= 512,
            "{name}: operator_message exceeded budget: {}",
            oversized_desc.operator_message.chars().count()
        );
        assert!(
            oversized_desc
                .operator_message
                .contains("RPC error -32602: Invalid params:")
                && oversized_desc.operator_message.contains('…')
                && oversized_desc.operator_message.contains(&expected_compat)
                && !oversized_desc.operator_message.contains(auth_help),
            "{name}: unexpected bounded RPC error: {}",
            oversized_desc.operator_message
        );

        // Blank RPC message omits trailing colon.
        let blank_rpc = acp_client_error_with_stderr(
            name,
            "ACP session/new failed",
            AcpError::Rpc {
                code: -32602,
                message: "  \n\t  ".into(),
                data: None,
            },
            None,
        )
        .to_string();
        assert!(
            blank_rpc.contains(&format!("RPC error -32602; {expected_compat}"))
                && !blank_rpc.contains(auth_help),
            "{name}: unexpected blank RPC error: {blank_rpc}"
        );

        // Other non-auth errors retain actionable non-credential wording.
        for (error, expected_reason) in [
            (
                AcpError::Timeout {
                    method: "session/new".into(),
                },
                "timeout",
            ),
            (AcpError::Closed, "connection lost"),
            (AcpError::Transport("broken pipe".into()), "connection lost"),
            (
                AcpError::Protocol("unexpected frame".into()),
                "incompatible response or unsupported option",
            ),
        ] {
            let rendered =
                acp_client_error_with_stderr(name, "ACP session/new failed", error, None)
                    .to_string();
            assert!(
                rendered.contains(expected_reason)
                    && rendered.contains(&expected_compat)
                    && !rendered.contains(auth_help),
                "{name}: unexpected non-auth error: {rendered}"
            );
        }

        // AuthenticationRequired continues to return structured `auth_error` with `auth_help`.
        let auth_error = acp_client_error_with_stderr(
            name,
            "ACP session/new failed",
            AcpError::AuthenticationRequired {
                message: "private".into(),
                auth_methods: vec!["gemini-api-key".into()],
            },
            Some("private".into()),
        );
        let auth_desc = crate::runtime_error::describe_runtime_error(&auth_error);
        assert_eq!(
            auth_desc.domain,
            crate::runtime_error::RuntimeErrorDomain::Runtime
        );
        assert_eq!(auth_desc.code, "auth_error");
        assert!(
            auth_desc.operator_message.contains(auth_help)
                && !auth_desc.operator_message.contains("private")
                && !auth_desc.operator_message.contains("gemini"),
            "{name}: unexpected auth_error: {}",
            auth_desc.operator_message
        );
    }
}

#[tokio::test]
async fn builtin_profiles_real_stdio_negotiate_and_reopen_without_replay() -> Result<()> {
    for profile in PROFILES {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let root = workspace.path();
        let exec = execution(root, true);
        setup(&runtime, root, profile);
        for msg in ["first", "second", "after idle"] {
            if msg == "after idle" {
                runtime.retire_acp_session("idle").await;
            }
            assert_eq!(
                run(&runtime, &exec, profile, msg, CancellationToken::new()).await?,
                "answer"
            );
        }
        runtime.retire_acp_session("test").await;
        let log = fs::read_to_string(root.join("wire"))?;
        assert_eq!(log.matches("initialize").count(), 2);
        assert_eq!(log.matches("session/new").count(), 1);
        assert_eq!(log.matches("session/load").count(), 1);
        assert_eq!(log.matches("session/prompt").count(), 3);
        assert!(log.contains("model=second") && log.contains("reasoning_effort=high"));
    }
    Ok(())
}

#[tokio::test]
async fn builtin_profiles_recheck_read_only_at_prompt_dispatch() -> Result<()> {
    for (case, allowed) in [
        ("notify-changed", false),
        ("notify-missing", false),
        ("notify-same", true),
        ("notify-before", true),
    ] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let root = workspace.path();
        setup(&runtime, root, "codex");
        fs::write(root.join("case"), case)?;
        let result = run(
            &runtime,
            &execution(root, false),
            "codex",
            "read",
            CancellationToken::new(),
        )
        .await;
        runtime.retire_acp_session("test").await;
        let wire = fs::read_to_string(root.join("wire"))?;
        assert!(wire.contains("mode=read-only") && wire.contains("reasoning_effort=high"));
        assert_eq!(wire.contains("session/prompt"), allowed, "{case}: {wire}");
        if allowed {
            assert_eq!(result?, "answer");
        } else {
            assert!(format!("{:#}", result.unwrap_err()).contains("read-only"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn builtin_profiles_fail_before_prompt_when_incompatible() -> Result<()> {
    for profile in PROFILES {
        for case in ["model", "reasoning_effort", "mode", "version", "auth"] {
            if profile == "dsh" && case == "mode" {
                continue;
            }
            let (_home, workspace, runtime) = acp_continuity_runtime();
            let root = workspace.path();
            setup(&runtime, root, profile);
            fs::write(root.join("case"), case)?;
            let result = run(
                &runtime,
                &execution(root, true),
                profile,
                "never",
                CancellationToken::new(),
            )
            .await;
            runtime.retire_acp_session("test").await;
            let err = format!("{:#}", result.unwrap_err());
            assert!(!err.contains("secret-fixture"), "{profile}: {case}");
            assert!(!fs::read_to_string(root.join("wire"))?.contains("session/prompt"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn builtin_profiles_rebuild_without_load_capability_or_on_profile_switch() -> Result<()> {
    let (_home, workspace, runtime) = acp_continuity_runtime();
    let root = workspace.path();
    let exec = execution(root, true);
    for (profile, case) in [
        ("dsh", "fresh"),
        ("dsh", "fresh"),
        ("codex", ""),
        ("claude-code", ""),
    ] {
        setup(&runtime, root, profile);
        fs::write(root.join("case"), case)?;
        run(&runtime, &exec, profile, "next", CancellationToken::new()).await?;
        runtime.retire_acp_session("idle").await;
    }
    let log = fs::read_to_string(root.join("wire"))?;
    assert_eq!(log.matches("session/new").count(), 4);
    assert!(!log.contains("session/load"));
    Ok(())
}

#[tokio::test]
async fn builtin_profiles_quarantine_unsettled_prompts_and_reap_before_reuse() -> Result<()> {
    for fault in ["error", "disconnect", "cancel"] {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let root = workspace.path();
        let exec = execution(root, true);
        setup(&runtime, root, "dsh");
        fs::write(root.join("fault"), fault)?;
        let cancel = CancellationToken::new();
        let request = run(&runtime, &exec, "dsh", "only-once", cancel.clone());
        let trigger = async {
            if fault == "cancel" {
                while !root.join("accepted").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                cancel.cancel();
            }
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(request, trigger)
        })
        .await?;
        assert!(result.unwrap_err().to_string().contains("uncertain"));
        assert!(runtime.agent_state().await?.acp_session_state.is_none());
        fs::remove_file(root.join("fault"))?;
        for message in ["independent", "next"] {
            runtime.retire_acp_session("idle").await;
            assert_eq!(
                run(&runtime, &exec, "dsh", message, CancellationToken::new()).await?,
                "answer"
            );
        }
        runtime.retire_acp_session("test").await;
        let log = fs::read_to_string(root.join("wire"))?;
        assert_eq!(log.matches("session/prompt").count(), 3);
        assert_eq!(log.matches("session/new").count(), 2);
        assert_eq!(log.matches("session/load").count(), 1);
    }
    Ok(())
}
