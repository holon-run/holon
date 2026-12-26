use super::*;
use crate::system::{WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind};
use holon_acp::harness::SandboxMode;
use holon_acp::PermissionOption;
use serde_json::json;

fn execution_with_access(
    root: &std::path::Path,
    access: Option<WorkspaceAccessMode>,
) -> EffectiveExecution {
    let view = crate::system::WorkspaceView::new(
        Some("ws-acp-matrix".into()),
        root.to_path_buf(),
        root.to_path_buf(),
        root.to_path_buf(),
        Some("canonical_root:ws-acp-matrix".into()),
        access,
        WorkspaceProjectionKind::CanonicalRoot,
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

fn permission_request(tool_call_id: &str, kind: &str, path: &std::path::Path) -> PermissionRequest {
    PermissionRequest {
        session_id: "sess-matrix".into(),
        tool_call: json!({
            "toolCallId": tool_call_id,
            "kind": kind,
            "rawInput": { "path": path.join("file.txt").to_string_lossy() }
        }),
        options: vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: None,
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "Reject".into(),
                kind: None,
            },
        ],
    }
}

#[tokio::test]
async fn acp_access_matrix_launch_and_resume_sandbox_and_permission_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // 1. Sandbox resolution matrix across {ReadOnly, Writable, Unauthorized}
    //    with default config and explicit sandbox overrides.
    let sandbox_matrix = [
        (
            "non_antigravity_read_only_default",
            "codex",
            None,
            Some(WorkspaceAccessMode::SharedRead),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
        (
            "non_antigravity_read_only_override_write_capped",
            "codex",
            Some(SandboxMode::WorkspaceWrite),
            Some(WorkspaceAccessMode::SharedRead),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
        (
            "non_antigravity_read_only_override_full_capped",
            "codex",
            Some(SandboxMode::FullAccess),
            Some(WorkspaceAccessMode::SharedRead),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
        (
            "non_antigravity_unauthorized_default_never_writes",
            "codex",
            None,
            None,
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::Unauthorized,
        ),
        (
            "non_antigravity_unauthorized_override_write_capped",
            "codex",
            Some(SandboxMode::WorkspaceWrite),
            None,
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::Unauthorized,
        ),
        (
            "non_antigravity_writable_default",
            "codex",
            None,
            Some(WorkspaceAccessMode::ExclusiveWrite),
            SandboxMode::WorkspaceWrite,
            WorkspaceEffectiveAccess::ReadWrite,
        ),
        (
            "non_antigravity_writable_read_only_sandbox_stays_read_only",
            "codex",
            Some(SandboxMode::ReadOnly),
            Some(WorkspaceAccessMode::ExclusiveWrite),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
        (
            "antigravity_writable_read_only_sandbox_stays_read_only",
            holon_acp::antigravity::NAME,
            Some(SandboxMode::ReadOnly),
            Some(WorkspaceAccessMode::ExclusiveWrite),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
        (
            "antigravity_unauthorized_stays_unauthorized",
            holon_acp::antigravity::NAME,
            None,
            None,
            SandboxMode::FullAccess,
            WorkspaceEffectiveAccess::Unauthorized,
        ),
        (
            "antigravity_read_only_override_write_capped",
            holon_acp::antigravity::NAME,
            Some(SandboxMode::WorkspaceWrite),
            Some(WorkspaceAccessMode::SharedRead),
            SandboxMode::ReadOnly,
            WorkspaceEffectiveAccess::ReadOnly,
        ),
    ];

    for (case, profile_name, override_sb, access_mode, expected_sb, expected_effective) in
        sandbox_matrix
    {
        let policy = holon_acp::AcpHarnessRegistry::with_builtin_profiles()
            .get(profile_name)
            .map(|spec| spec.policy)
            .unwrap_or_default();
        let resolved_sb = resolve_acp_sandbox_mode(policy, override_sb, access_mode);
        assert_eq!(resolved_sb, expected_sb, "case={case}: sandbox mismatch");
        let exec = execution_with_access(root, access_mode);
        let effective = effective_acp_workspace_access(&exec, resolved_sb);
        assert_eq!(
            effective, expected_effective,
            "case={case}: effective access mismatch"
        );
    }

    // 2. Permission gate matrix across {ReadOnly, Writable, Writable+ReadOnlySandbox, Unauthorized}
    //    x {Launch (no grants), Resume (with prior persisted write + read session grants)}.
    let trust_domain = root.to_string_lossy().into_owned();
    let prior_grants = vec![
        crate::types::AcpSessionGrant {
            tool_kind: Some("edit".into()),
            path_scope: Some(root.join("file.txt").to_string_lossy().into_owned()),
            trust_domain: trust_domain.clone(),
        },
        crate::types::AcpSessionGrant {
            tool_kind: Some("read".into()),
            path_scope: Some(root.join("file.txt").to_string_lossy().into_owned()),
            trust_domain,
        },
    ];

    let gate_matrix = [
        (
            "read_only",
            Some(WorkspaceAccessMode::SharedRead),
            SandboxMode::ReadOnly,
            true,
            false,
            Some("bound_workspace_is_read_only"),
        ),
        (
            "writable_workspace_write",
            Some(WorkspaceAccessMode::ExclusiveWrite),
            SandboxMode::WorkspaceWrite,
            true,
            true,
            None,
        ),
        (
            "writable_with_read_only_sandbox",
            Some(WorkspaceAccessMode::ExclusiveWrite),
            SandboxMode::ReadOnly,
            true,
            false,
            Some("bound_workspace_is_read_only"),
        ),
        (
            "unauthorized_missing_access_proof",
            None,
            SandboxMode::ReadOnly,
            false,
            false,
            Some("bound_workspace_unauthorized"),
        ),
    ];

    for (
        case,
        access_mode,
        sandbox,
        expect_read_allowed,
        expect_write_allowed,
        expected_reject_reason,
    ) in gate_matrix
    {
        for phase in ["launch", "resume"] {
            let exec = execution_with_access(root, access_mode);
            let effective = effective_acp_workspace_access(&exec, sandbox);
            let gate = AcpPermissionGate::with_effective_access(
                &exec,
                effective,
                AcpPermissionMode::Unattended,
                None,
            );
            if phase == "resume" {
                gate.load_grants(&prior_grants);
            }

            let read_outcome = gate
                .decide(&permission_request("c-read", "read", root))
                .await;
            let read_allowed = matches!(
                read_outcome,
                PermissionOutcome::Selected { ref option_id } if option_id == "allow_once"
            );
            assert_eq!(
                read_allowed, expect_read_allowed,
                "case={case} phase={phase}: read outcome mismatch: {read_outcome:?}"
            );

            let write_outcome = gate
                .decide(&permission_request("c-edit", "edit", root))
                .await;
            let write_allowed = matches!(
                write_outcome,
                PermissionOutcome::Selected { ref option_id } if option_id == "allow_once"
            );
            assert_eq!(
                write_allowed, expect_write_allowed,
                "case={case} phase={phase}: write outcome mismatch: {write_outcome:?}"
            );

            if let Some(reason) = expected_reject_reason {
                let recorded = gate.recorded();
                let write_decision = recorded
                    .iter()
                    .find(|d| d["tool_call_id"] == "c-edit")
                    .expect("write decision recorded");
                assert_eq!(
                    write_decision["reason"], reason,
                    "case={case} phase={phase}: unexpected rejection reason"
                );
            }
        }
    }
}

#[tokio::test]
async fn acp_resume_downgrade_to_read_only_unauthorized_or_read_only_sandbox_rebuilds_and_preserves_ceilings(
) {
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
    let writable = execution_with_access(root.path(), Some(WorkspaceAccessMode::ExclusiveWrite));
    let read_only = execution_with_access(root.path(), Some(WorkspaceAccessMode::SharedRead));
    let unauthorized = execution_with_access(root.path(), None);

    // Turn 1: launch writable, persist session + write grant.
    turn(&runtime, &writable, "launch writable").await;
    let persisted = runtime
        .agent_state()
        .await
        .unwrap()
        .acp_session_state
        .expect("session persisted");
    runtime
        .persist_acp_session_grants(
            &persisted.resume_session_id,
            vec![crate::types::AcpSessionGrant {
                tool_kind: Some("edit".into()),
                path_scope: Some(root.path().join("a.txt").to_string_lossy().into_owned()),
                trust_domain: root.path().to_string_lossy().into_owned(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(peer.handshakes(), 1);

    // Turn 2: resume under ReadOnly -> rebuilds resident, resumes logical session, gate stays read-only.
    turn(&runtime, &read_only, "resume read_only").await;
    assert_eq!(peer.handshakes(), 2);
    assert_eq!(peer.method_count("session/resume"), 1);
    {
        let resident = runtime.inner.acp_session.lock().await;
        let session = resident.as_ref().expect("resident session");
        assert_eq!(session.bound_access, WorkspaceEffectiveAccess::ReadOnly);
        assert!(!session.bound_writable);
    }

    // Turn 3: resume under Unauthorized (missing access proof) -> rebuilds resident, never defaults to write.
    turn(&runtime, &unauthorized, "resume unauthorized").await;
    assert_eq!(peer.handshakes(), 3);
    assert_eq!(peer.method_count("session/resume"), 2);
    {
        let resident = runtime.inner.acp_session.lock().await;
        let session = resident.as_ref().expect("resident session");
        assert_eq!(session.bound_access, WorkspaceEffectiveAccess::Unauthorized);
        assert!(!session.bound_writable);
    }

    // Turn 4: resume under Writable workspace WITH explicit read_only sandbox -> sandbox stays read-only.
    let mut ro_overrides = crate::config::AcpHarnessProfileConfigFile::default();
    ro_overrides.sandbox = Some("read_only".into());
    let mut ro_config = crate::config::AcpConfigFile::default();
    ro_config
        .profiles
        .insert(holon_acp::antigravity::NAME.into(), ro_overrides);
    runtime.set_acp_config_for_test(ro_config);
    turn(&runtime, &writable, "resume writable in read_only sandbox").await;
    assert_eq!(peer.handshakes(), 4);
    assert_eq!(peer.method_count("session/resume"), 3);
    {
        let resident = runtime.inner.acp_session.lock().await;
        let session = resident.as_ref().expect("resident session");
        assert_eq!(session.bound_sandbox, SandboxMode::ReadOnly);
        assert_eq!(session.bound_access, WorkspaceEffectiveAccess::ReadOnly);
        assert!(!session.bound_writable);
    }

    // Turn 5: restore default sandbox with Writable workspace -> legitimate writes work again.
    runtime.set_acp_config_for_test(crate::config::AcpConfigFile::default());
    turn(&runtime, &writable, "resume writable normal sandbox").await;
    assert_eq!(peer.handshakes(), 5);
    assert_eq!(peer.method_count("session/resume"), 4);
    {
        let resident = runtime.inner.acp_session.lock().await;
        let session = resident.as_ref().expect("resident session");
        assert_eq!(session.bound_access, WorkspaceEffectiveAccess::ReadWrite);
        assert!(session.bound_writable);
    }
}

#[test]
fn acp_model_cache_key_does_not_default_missing_access_to_write() {
    use crate::runtime::acp_model::compute_acp_model_cache_key_with_env;
    use std::collections::BTreeMap;
    use std::path::Path;

    // Antigravity with explicit workspace_write override must cap ReadOnly and None to ReadOnly,
    // keeping them distinct from ExclusiveWrite.
    let driver = crate::types::AgentExecutionDriver {
        kind: crate::types::AgentExecutionDriverKind::Acp,
        harness_profile: Some(holon_acp::antigravity::NAME.into()),
        role: None,
    };
    let mut config = crate::config::AcpConfigFile::default();
    config.profiles.insert(
        holon_acp::antigravity::NAME.into(),
        crate::config::AcpHarnessProfileConfigFile {
            sandbox: Some("workspace_write".into()),
            ..Default::default()
        },
    );
    let env = BTreeMap::new();
    let root = Some(Path::new("/tmp/ws-cache-matrix"));

    let key_write = compute_acp_model_cache_key_with_env(
        &driver,
        &config,
        root,
        Some(WorkspaceAccessMode::ExclusiveWrite),
        &env,
    )
    .expect("write key");
    let key_read = compute_acp_model_cache_key_with_env(
        &driver,
        &config,
        root,
        Some(WorkspaceAccessMode::SharedRead),
        &env,
    )
    .expect("read key");
    let key_none =
        compute_acp_model_cache_key_with_env(&driver, &config, root, None, &env).expect("none key");

    assert_eq!(
        key_none, key_read,
        "missing access proof must align with ReadOnly sandbox, not ExclusiveWrite"
    );
    assert_ne!(
        key_none, key_write,
        "missing access proof must not share a writable sandbox cache key"
    );
}
