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
    for name in PROFILES {
        let binding = binding(name);
        resolve_profile(&config, &binding, &home)?;
        for exec in [&attached, &other_workspace, &worktree] {
            let err = resolve_profile(&config, &binding, exec)
                .err()
                .expect("additional workspace or root must be rejected");
            assert_eq!(
                err.to_string(),
                format!("ACP profile `{name}` requires a single execution root; remove additional workspaces")
            );
        }
    }
    resolve_profile(&config, &binding("antigravity"), &attached)?;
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
