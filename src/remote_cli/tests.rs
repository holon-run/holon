use std::collections::BTreeSet;

use clap::Parser;
use holon_runtime::types::{AgentInvocationContext, AuthorityClass};

use crate::{
    cli::{collect_snapshot, Cli},
    profile_cli::validate_cli_profile_matrix_with_caller,
    remote_cli::{
        classify_leaf_remote_policy, classify_remote_skill_source,
        parse_control_enqueue_compatibility, sanitize_remote_invocation_context, RemoteLeafPolicy,
        RemoteSkillSource,
    },
};

fn caller(agent_id: &str) -> AgentInvocationContext {
    AgentInvocationContext {
        caller_agent_id: agent_id.to_string(),
        source_task_id: Some("task_local_1".into()),
        source_turn_id: Some("turn_local_1".into()),
        source_work_item_id: Some("wi_local_1".into()),
        source_activation_id: Some("act_local_1".into()),
        inherited_authority_class: Some(AuthorityClass::RuntimeInstruction),
    }
}

#[test]
fn every_cli_leaf_command_has_explicit_remote_policy() {
    let snapshot = collect_snapshot();
    let all_paths: BTreeSet<String> = snapshot.iter().map(|entry| entry.path.clone()).collect();
    let leaves: Vec<String> = all_paths
        .iter()
        .filter(|path| {
            let prefix = format!("{path}.");
            !all_paths.iter().any(|other| other.starts_with(&prefix))
        })
        .cloned()
        .collect();
    assert!(
        !leaves.is_empty(),
        "expected non-empty CLI command tree leaves"
    );

    let mut unclassified = Vec::new();
    for leaf in &leaves {
        let segments: Vec<&str> = leaf.split('.').collect();
        if classify_leaf_remote_policy(&segments).is_none() {
            unclassified.push(leaf.clone());
        }
    }
    assert!(
        unclassified.is_empty(),
        "unclassified CLI leaf commands in remote matrix: {unclassified:?}"
    );
    assert_eq!(
        classify_leaf_remote_policy(&["docs"]),
        Some(RemoteLeafPolicy::StaticLocal)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["commands"]),
        Some(RemoteLeafPolicy::StaticLocal)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["config", "schema"]),
        Some(RemoteLeafPolicy::StaticLocal)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["events", "tail"]),
        Some(RemoteLeafPolicy::RemoteConditional)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["debug", "prompt"]),
        Some(RemoteLeafPolicy::RemoteConditional)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["agent", "invocation"]),
        Some(RemoteLeafPolicy::RemoteSupported)
    );
    assert_eq!(
        classify_leaf_remote_policy(&["serve"]),
        Some(RemoteLeafPolicy::LocalOnly)
    );
}

#[test]
fn remote_static_outputs_remain_local_and_local_only_modes_fail_with_exit_2() {
    for allowed in [
        vec!["holon", "--profile", "lab", "docs"],
        vec!["holon", "--profile", "lab", "commands"],
        vec!["holon", "--profile", "lab", "config", "schema"],
    ] {
        let cli = Cli::try_parse_from(&allowed).unwrap();
        validate_cli_profile_matrix_with_caller(cli.profile.as_deref(), &cli.command, None)
            .unwrap_or_else(|err| {
                panic!("expected static local command {allowed:?} to succeed: {err}")
            });
    }

    for rejected in [
        vec!["holon", "--profile", "lab", "context"],
        vec!["holon", "--profile", "lab", "serve"],
        vec!["holon", "--profile", "lab", "onboard"],
        vec!["holon", "--profile", "lab", "run", "hello"],
        vec!["holon", "--profile", "lab", "memory-index", "rebuild"],
        vec!["holon", "--profile", "lab", "models-dev", "validate"],
        vec![
            "holon",
            "--profile",
            "lab",
            "events",
            "tail",
            "--agent",
            "peer-b",
            "--offline",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "debug",
            "prompt",
            "--agent",
            "peer-b",
            "--offline",
            "hello",
        ],
        vec!["holon", "--profile", "lab", "daemon", "start"],
        vec!["holon", "--profile", "lab", "daemon", "restart"],
        vec!["holon", "--profile", "lab", "daemon", "prepare-update"],
        vec!["holon", "--profile", "lab", "daemon", "logs"],
        vec!["holon", "--profile", "lab", "daemon", "validate-startup"],
        vec!["holon", "--profile", "lab", "daemon", "quarantine"],
        vec!["holon", "--profile", "lab", "debug", "latency"],
        vec!["holon", "--profile", "lab", "debug", "runtime-db", "audit"],
        vec!["holon", "--profile", "lab", "debug", "scheduler-recovery"],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "get",
            "model.default",
        ],
        vec!["holon", "--profile", "lab", "config", "list"],
        vec!["holon", "--profile", "lab", "config", "doctor"],
        vec!["holon", "--profile", "lab", "config", "web-providers"],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "models",
            "refresh",
            "--provider",
            "openai",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "providers",
            "doctor",
            "openai",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "credentials",
            "--offline",
            "list",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "credentials",
            "import",
            "gh-tok",
            "--from",
            "gh",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "credentials",
            "oauth",
            "logout",
            "my-oauth",
        ],
    ] {
        let cli = Cli::try_parse_from(&rejected).unwrap();
        let err =
            validate_cli_profile_matrix_with_caller(cli.profile.as_deref(), &cli.command, None)
                .expect_err(&format!("expected local-only rejection for {rejected:?}"));
        let clap_err = err
            .downcast_ref::<clap::Error>()
            .unwrap_or_else(|| panic!("expected exit-2 clap error for {rejected:?}, got {err}"));
        assert_eq!(clap_err.exit_code(), 2, "for {rejected:?}");
    }
}

#[test]
fn remote_requires_explicit_targets_and_rejects_self_filters() {
    let caller_a = caller("peer-a");
    let caller_b = caller("peer-b");

    // Missing explicit target or `self` selector rejected with exit 2 even when caller A exists.
    for rejected in [
        vec!["holon", "--profile", "lab", "prompt", "hello"],
        vec!["holon", "--profile", "lab", "tail"],
        vec!["holon", "--profile", "lab", "transcript"],
        vec!["holon", "--profile", "lab", "control", "stop"],
        vec!["holon", "--profile", "lab", "events", "tail"],
        vec!["holon", "--profile", "lab", "events", "stream"],
        vec!["holon", "--profile", "lab", "agent", "get"],
        vec!["holon", "--profile", "lab", "agent", "status"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "rename",
            "--name",
            "new",
            "self",
        ],
        vec!["holon", "--profile", "lab", "agent", "start"],
        vec!["holon", "--profile", "lab", "agent", "stop"],
        vec!["holon", "--profile", "lab", "agent", "abort"],
        vec!["holon", "--profile", "lab", "agent", "model", "get"],
        vec!["holon", "--profile", "lab", "agent", "timezone", "get"],
        vec!["holon", "--profile", "lab", "agent", "acp-model", "get"],
        vec!["holon", "--profile", "lab", "agent", "trigger", "status"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "list",
            "--parent",
            "self",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "list",
            "--supervisor",
            "self",
        ],
        vec!["holon", "--profile", "lab", "task", "list"],
        vec!["holon", "--profile", "lab", "work-item", "list"],
        vec!["holon", "--profile", "lab", "timer", "list"],
        vec!["holon", "--profile", "lab", "memory", "get", "doc:1"],
        vec![
            "holon",
            "--profile",
            "lab",
            "memory",
            "search",
            "q",
            "--agent",
            "self",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "queue",
            "messages",
            "--agent",
            "self",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "queue",
            "inspect",
            "--agent",
            "self",
            "msg_1",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "queue",
            "promote",
            "--agent",
            "self",
            "msg_1",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "queue",
            "inject",
            "--agent",
            "self",
            "msg_1",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "queue",
            "discard",
            "--agent",
            "self",
            "--reason",
            "obsolete",
            "msg_1",
        ],
        vec!["holon", "--profile", "lab", "inbox", "status"],
        vec!["holon", "--profile", "lab", "connector", "list"],
        vec!["holon", "--profile", "lab", "skills", "list"],
        vec!["holon", "--profile", "lab", "workspace", "list"],
        vec!["holon", "--profile", "lab", "workspace", "status"],
        vec!["holon", "--profile", "lab", "debug", "prompt", "hello"],
        // Cross-node delivery requires an explicit existing target; self is never resolved.
        vec!["holon", "--profile", "lab", "agent", "send", "self", "hi"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "send",
            "--from",
            "self",
            "peer-b",
            "hi",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "invoke",
            "--agent",
            "self",
            "hi",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "invoke",
            "--new-subagent",
            "hi",
        ],
        // Remote enqueue requires explicit `--agent` even with valid local caller A.
        vec!["holon", "--profile", "lab", "agent", "enqueue", "follow up"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "enqueue",
            "--agent",
            "self",
            "follow up",
        ],
    ] {
        let cli = Cli::try_parse_from(&rejected).unwrap();
        let err = validate_cli_profile_matrix_with_caller(
            cli.profile.as_deref(),
            &cli.command,
            Some(&caller_a),
        )
        .expect_err(&format!(
            "expected remote validation error for {rejected:?}"
        ));
        let clap_err = err
            .downcast_ref::<clap::Error>()
            .unwrap_or_else(|| panic!("expected exit-2 clap error for {rejected:?}, got {err}"));
        assert_eq!(clap_err.exit_code(), 2, "for {rejected:?}");
    }

    // The shared remote login, not the declared caller, determines prompt admission.
    let prompt_cli = Cli::try_parse_from([
        "holon",
        "--profile",
        "lab",
        "prompt",
        "--agent",
        "peer-b",
        "hi",
    ])
    .unwrap();
    validate_cli_profile_matrix_with_caller(
        prompt_cli.profile.as_deref(),
        &prompt_cli.command,
        Some(&caller_a),
    )
    .unwrap();

    // Operator (no caller) remote `prompt --agent peer-b` succeeds validation.
    validate_cli_profile_matrix_with_caller(
        prompt_cli.profile.as_deref(),
        &prompt_cli.command,
        None,
    )
    .unwrap();

    // Omitting --from selects cross-node delivery regardless of local caller context.
    for allowed in [
        vec!["holon", "--profile", "lab", "agent", "send", "peer-b", "hi"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "invoke",
            "--agent",
            "peer-b",
            "hi",
        ],
        vec!["holon", "--profile", "lab", "agent", "invocation", "inv_1"],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "send",
            "--from",
            "peer-b",
            "peer-c",
            "check status",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "invoke",
            "--from",
            "peer-b",
            "--agent",
            "peer-c",
            "delegate",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "invoke",
            "--from",
            "peer-b",
            "--new-subagent",
            "delegate",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "agent",
            "enqueue",
            "--agent",
            "peer-b",
            "continue",
        ],
    ] {
        let cli = Cli::try_parse_from(&allowed).unwrap();
        for ctx in [None, Some(&caller_a), Some(&caller_b)] {
            validate_cli_profile_matrix_with_caller(cli.profile.as_deref(), &cli.command, ctx)
                .unwrap_or_else(|err| {
                    panic!("expected {allowed:?} with ctx={ctx:?} to pass: {err}")
                });
        }
    }
}

#[test]
fn remote_rejects_ambiguous_relative_paths_and_never_probes_local_skill_dirs() {
    for rejected in [
        vec!["holon", "--profile", "lab", "workspace", "repair", "./repo"],
        vec![
            "holon",
            "--profile",
            "lab",
            "workspace",
            "attach",
            "--agent",
            "peer-b",
            "relative/dir",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "workspace",
            "switch",
            "--agent",
            "peer-b",
            "--path",
            "./ws",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "workspace",
            "worktree",
            "create",
            "--agent",
            "peer-b",
            "--workspace-id",
            "ws-1",
            "--branch",
            "feat/x",
            "--base-ref",
            "main",
            "--path",
            "./wt",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "workspace",
            "worktree",
            "remove",
            "--agent",
            "peer-b",
            "--path",
            "./wt",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "task",
            "run",
            "--agent",
            "peer-b",
            "--cmd",
            "pwd",
            "--workdir",
            "./sub",
            "check",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "skills",
            "add",
            "./local-skill",
        ],
        vec!["holon", "--profile", "lab", "skills", "add", "bare-skill"],
        vec![
            "holon",
            "--profile",
            "lab",
            "skills",
            "install",
            "--agent",
            "peer-b",
            "./local-skill",
        ],
        vec![
            "holon",
            "--profile",
            "lab",
            "config",
            "connector",
            "import",
            "demo",
            "--version",
            "1.0.0",
            "--base-url",
            "https://api.example.com",
            "--file",
            "./openapi.yaml",
        ],
    ] {
        let cli = Cli::try_parse_from(&rejected).unwrap();
        let err =
            validate_cli_profile_matrix_with_caller(cli.profile.as_deref(), &cli.command, None)
                .expect_err(&format!(
                    "expected relative-path rejection for {rejected:?}"
                ));
        let clap_err = err.downcast_ref::<clap::Error>().expect("clap exit 2");
        assert_eq!(clap_err.exit_code(), 2, "for {rejected:?}");
    }

    assert_eq!(
        classify_remote_skill_source("lab", "holon skills install", "my-skill", true).unwrap(),
        RemoteSkillSource::Named("my-skill".into())
    );
    assert_eq!(
        classify_remote_skill_source("lab", "holon skills add", "/srv/skills/foo", false).unwrap(),
        RemoteSkillSource::AbsoluteRemotePath("/srv/skills/foo".into())
    );
}

#[test]
fn sanitize_remote_invocation_context_strips_local_bindings_only() {
    let ctx = caller("peer-a");
    let sanitized = sanitize_remote_invocation_context(Some(ctx)).expect("present");
    assert_eq!(sanitized.caller_agent_id, "peer-a");
    assert_eq!(
        sanitized.inherited_authority_class,
        Some(AuthorityClass::RuntimeInstruction)
    );
    assert!(sanitized.source_task_id.is_none());
    assert!(sanitized.source_turn_id.is_none());
    assert!(sanitized.source_work_item_id.is_none());
    assert!(sanitized.source_activation_id.is_none());
}

#[test]
fn prompt_provenance_requires_a_matching_clean_git_build_or_stable_baseline() {
    let client = "0.65.0 (abc1234)";
    for version in [client, "0.66.0", "v0.66.1 (abcdef1)", "1.0.0"] {
        assert!(
            super::supports_prompt_provenance(version, client),
            "{version}"
        );
    }
    for version in [
        "",
        "0.65.0",
        "0.65.9",
        "0.65.0 (badsha)",
        "0.65.0 (abc1234-dirty)",
        "0.66.0 (abc1234-dirty)",
        "0.65.0-beta.20261229",
        "0.65.0-nightly",
        "0.66.0-beta.1",
        "0.66.0 unknown",
        "1.0",
    ] {
        assert!(
            !super::supports_prompt_provenance(version, version),
            "{version}"
        );
    }
    assert!(!super::supports_prompt_provenance(
        "0.65.0 (1234567)",
        client
    ));
}

#[test]
fn control_enqueue_compatibility_matches_proven_baseline_and_rejects_old_or_indistinguishable() {
    let client_ver = "0.64.0 (abc1234)";

    // Accepted: proven >= v0.64.0-beta.20261224, newer minor/patch, or exact same build.
    for (ver, proto) in [
        ("0.64.0-beta.20261224", 1),
        ("0.64.0-beta.20261224 (9bbb620287aa)", 1),
        ("v0.64.0-beta.20261224 (9bbb620287aa)", 1),
        ("0.64.0-beta.20261225.2 (deadbeef)", 1),
        ("0.64.1", 1),
        ("0.65.0 (abcdef)", 1),
        ("1.0.0", 2),
        (client_ver, 1),
    ] {
        parse_control_enqueue_compatibility(ver, proto, client_ver)
            .unwrap_or_else(|e| panic!("expected compatible for ({ver:?}, {proto}): {e}"));
    }

    // Rejected: old releases, missing/zero fields, and indistinguishable untagged 0.64.0 builds.
    for (ver, proto) in [
        ("", 1),
        ("0.64.0-beta.20261224", 0),
        ("0.64.0-beta.20261223", 1),
        ("0.64.0-beta.20261223 (1234567890ab)", 1),
        ("0.64.0-beta.20261218.2 (abcdef)", 1),
        ("0.63.0 (abcdef)", 1),
        ("0.64.0", 1),
        ("0.64.0 (0000000)", 1),
        ("0.64.0 (other-dirty)", 1),
        ("0.64.0-alpha.20261224", 1),
        ("unknown", 1),
    ] {
        assert!(
            parse_control_enqueue_compatibility(ver, proto, client_ver).is_err(),
            "expected incompatible rejection for ({ver:?}, {proto})"
        );
    }
}
