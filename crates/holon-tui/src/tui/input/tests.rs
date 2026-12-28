use super::{
    onboarding_runtime_config_status, parse_agent_slash_action, parse_composer_submission,
    parse_skill_catalog_entries, should_treat_enter_as_paste_newline_state, slash_command_spec,
    slash_help_lines, slash_menu_enter_submission, slash_menu_specs, slash_prompt_lines,
    AgentSlashAction, ComposerSubmission, SlashCommand,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use std::time::Instant;

#[test]
fn parse_composer_submission_routes_chat_submissions() {
    let cases = [
        ("plain_chat", "hello world", "hello world"),
        ("escaped_slash_prefixed_chat", "//hello", "/hello"),
        ("slash_display_is_not_a_command", "/display", "/display"),
        ("unknown_slash_submits_as_chat", "/unknown", "/unknown"),
        (
            "slash_interrupt_submits_as_chat",
            "/interrupt",
            "/interrupt",
        ),
        ("slash_path_submits_as_chat", "/tmp/file", "/tmp/file"),
        (
            "slash_absolute_path_submits_as_chat",
            "/Users/example/project",
            "/Users/example/project",
        ),
    ];
    for (case, input, expected_chat) in cases {
        assert_eq!(
            parse_composer_submission(input).unwrap(),
            Some(ComposerSubmission::Chat(expected_chat.into())),
            "case={case}"
        );
    }
}

#[test]
fn parses_skill_catalog_entries_from_response() {
    let entries = parse_skill_catalog_entries(&json!({
        "catalog": [{
            "name": "ghx",
            "skill_id": "agent:ghx",
            "description": "GitHub CLI workflows",
            "scope": "agent",
            "root_id": "agent_home:holon-dev",
            "skill_dir": "ghx",
            "path": "/agent/skills/ghx"
        }]
    }))
    .expect("catalog entries");

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "ghx");
    assert_eq!(entries[0].description, "GitHub CLI workflows");
}

#[test]
fn paste_newline_heuristic_cases() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let cases = [
        ("slash_commands_not_intercepted", "/skills", false),
        ("plain_text_bursts_intercepted", "hello", true),
    ];
    for (case, buffer, expected) in cases {
        assert_eq!(
            should_treat_enter_as_paste_newline_state(buffer, enter, 1, Some(Instant::now())),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn parses_safe_slash_commands() {
    assert_eq!(
        parse_composer_submission("/help").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Help, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/refresh").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Refresh, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/model").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Model, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/onboard").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Onboard, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/clear-status").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::ClearStatus, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/debug-prompt").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::DebugPrompt, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/abort").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Abort, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/vim").unwrap(),
        Some(ComposerSubmission::Slash(SlashCommand::Vim, vec![]))
    );
    assert_eq!(
        parse_composer_submission("/agent start").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::Agent,
            vec!["start".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/agent stop").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::Agent,
            vec!["stop".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/agent switch pause").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::Agent,
            vec!["switch".into(), "pause".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/agent create worker").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::Agent,
            vec!["create".into(), "worker".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/skill-catalog").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::SkillCatalog,
            vec![]
        ))
    );
    assert_eq!(
        parse_composer_submission("/skill-add ghx --copy").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::SkillAdd,
            vec!["ghx".into(), "--copy".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/skill-enable ghx --copy").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::SkillEnable,
            vec!["ghx".into(), "--copy".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/skill-remove ghx").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::SkillRemove,
            vec!["ghx".into()]
        ))
    );
    assert_eq!(
        parse_composer_submission("/skill-disable ghx").unwrap(),
        Some(ComposerSubmission::Slash(
            SlashCommand::SkillDisable,
            vec!["ghx".into()]
        ))
    );
}

#[test]
fn parse_composer_submission_rejects_invalid_slash_commands() {
    let cases = [
        ("empty_slash_command", "/", "empty slash command; use /help"),
        (
            "no_argument_command_rejects_arguments",
            "/help extra",
            "does not accept arguments",
        ),
        (
            "agent_requires_subcommand",
            "/agent",
            "requires a subcommand",
        ),
        (
            "agent_unknown_subcommand",
            "/agent default extra",
            "unknown /agent subcommand 'default'",
        ),
        (
            "agent_accepts_at_most_one_agent_id",
            "/agent start default extra",
            "accepts at most one agent id",
        ),
        (
            "agent_switch_expects_exactly_one_id",
            "/agent switch",
            "switch expects exactly one agent id",
        ),
        (
            "agent_create_expects_exactly_one_name",
            "/agent create",
            "create expects exactly one agent name",
        ),
        (
            "multiline_submission_rejected",
            "/help\nmore",
            "slash commands must be submitted on a single line",
        ),
    ];
    for (case, input, expected_error) in cases {
        let err = parse_composer_submission(input)
            .expect_err(&format!("case={case}: expected rejection of '{input}'"));
        assert!(
            err.to_string().contains(expected_error),
            "case={case}: error '{err}' does not contain '{expected_error}'"
        );
    }
}

#[test]
fn agent_slash_lifecycle_actions_map_to_control_actions() {
    assert_eq!(
        parse_agent_slash_action(&["start".into()]).unwrap(),
        AgentSlashAction::Control {
            action: crate::types::ControlAction::Start,
            agent_id: None,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&["stop".into()]).unwrap(),
        AgentSlashAction::Control {
            action: crate::types::ControlAction::Stop,
            agent_id: None,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&["switch".into(), "pause".into()]).unwrap(),
        AgentSlashAction::Switch("pause".into())
    );
    assert_eq!(
        parse_agent_slash_action(&["create".into(), "worker".into()]).unwrap(),
        AgentSlashAction::Create("worker".into())
    );
    let err = parse_agent_slash_action(&["status".into()]).unwrap_err();
    assert!(err
        .to_string()
        .contains("unknown /agent subcommand 'status'"));
    let err = parse_agent_slash_action(&["pause".into()]).unwrap_err();
    assert!(err.to_string().contains("use /agent stop [agent-id]"));
    let err = parse_agent_slash_action(&["resume".into()]).unwrap_err();
    assert!(err.to_string().contains("use /agent start [agent-id]"));
}

#[test]
fn agent_slash_delete_action_parses() {
    assert_eq!(
        parse_agent_slash_action(&["delete".into()]).unwrap(),
        AgentSlashAction::Delete {
            agent_id: None,
            cascade_supervised_children: false,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&["delete".into(), "agent-1".into()]).unwrap(),
        AgentSlashAction::Delete {
            agent_id: Some("agent-1".into()),
            cascade_supervised_children: false,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&["delete".into(), "--cascade-supervised-children".into()])
            .unwrap(),
        AgentSlashAction::Delete {
            agent_id: None,
            cascade_supervised_children: true,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&["delete".into(), "--cascade-private-children".into()]).unwrap(),
        AgentSlashAction::Delete {
            agent_id: None,
            cascade_supervised_children: true,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&[
            "delete".into(),
            "agent-1".into(),
            "--cascade-supervised-children".into()
        ])
        .unwrap(),
        AgentSlashAction::Delete {
            agent_id: Some("agent-1".into()),
            cascade_supervised_children: true,
        }
    );
    assert_eq!(
        parse_agent_slash_action(&[
            "delete".into(),
            "agent-1".into(),
            "--cascade-private-children".into()
        ])
        .unwrap(),
        AgentSlashAction::Delete {
            agent_id: Some("agent-1".into()),
            cascade_supervised_children: true,
        }
    );
    let err = parse_agent_slash_action(&["delete".into(), "agent-1".into(), "agent-2".into()])
        .unwrap_err();
    assert!(err.to_string().contains("accepts at most one agent id"));
}

#[test]
fn slash_prompt_activation_cases() {
    let cases = [
        ("lists_candidates_for_prefix", "/de", true),
        ("ignores_escaped_slash_chat", "//hello", false),
    ];
    for (case, buffer, active) in cases {
        let lines = slash_prompt_lines(buffer);
        assert_eq!(lines.is_some(), active, "case={case}");
    }
    assert!(
        slash_menu_specs("/mo\nextra").is_empty(),
        "case=multiline_input_ignored"
    );
    let lines = slash_prompt_lines("   /help").expect("case=leading_whitespace_matches_submit");
    assert!(
        lines[0].contains(">/help"),
        "case=leading_whitespace_matches_submit"
    );
    let lines = slash_prompt_lines("/de").expect("case=candidate_details");
    assert!(
        lines[0].contains(">/debug-prompt"),
        "case=candidate_details"
    );
    assert!(
        lines[1].contains("open debug prompt dialog"),
        "case=candidate_details"
    );
}

#[test]
fn slash_menu_enter_submission_cases() {
    let cases = [
        (
            "model",
            "/model",
            vec![("/", "/model"), ("/mo", "/model"), ("   /mo  ", "/model")],
        ),
        (
            "agent_preserves_arguments",
            "/agent",
            vec![
                ("/ag default", "/agent default"),
                ("   /agent default  ", "/agent default"),
            ],
        ),
    ];
    for (case, command, inputs) in cases {
        let spec = slash_command_spec(command).expect(&format!("case={case}: spec"));
        for (input, expected) in inputs {
            assert_eq!(
                slash_menu_enter_submission(input, spec),
                expected,
                "case={case}: {input}"
            );
        }
    }
}

#[test]
fn slash_help_includes_current_commands() {
    let help = slash_help_lines().join("\n");
    for command in [
        "/help",
        "/agents",
        "/events",
        "/model",
        "/onboard",
        "/tasks",
        "/transcript",
        "/state",
        "/refresh",
        "/clear-status",
        "/debug-prompt",
        "/abort",
        "/vim",
        "/agent switch <agent-id>|create <name>|start [agent-id]|stop [agent-id]|delete [agent-id]",
        "/skills",
        "/skill-catalog",
        "/skill-add <source> [--remote] [--skill <name>] [--copy]",
        "/skill-remove <name>",
        "/skill-enable <name> [--copy]",
        "/skill-disable <name>",
    ] {
        assert!(help.contains(command), "help missing {command}");
    }
}

#[test]
fn onboarding_runtime_config_status_reports_restart_and_rejection() {
    let runtime_surface = holon_client::wire::RuntimeConfigSurface {
        available_acp_harness_profiles: vec![],
        default_acp_harness_profile: None,
        model_default: "anthropic/claude-sonnet-4-6".into(),
        model_fallbacks: Vec::new(),
        vision_default: None,
        image_generation_default: None,
        decision: Default::default(),
        model_catalog: Vec::new(),
        unknown_model_fallback_configured: false,
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: 4096,
        max_tool_output_tokens: 16384,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        command_task_min_free_disk_bytes: 5 * 1024 * 1024 * 1024,
        command_task_min_free_disk_percent: 0,
        disable_provider_fallback: false,
        runtime_db_retention: Default::default(),
        providers: Vec::new(),
        web_search: holon_client::wire::RuntimeWebSearchSummary {
            enabled: false,
            builtin_provider_enabled: false,
            provider: "duckduckgo".into(),
            mode: "fallback".into(),
            providers: Vec::new(),
            max_results: 5,
            max_provider_attempts: 2,
        },
        available_search_provider_kinds: Vec::new(),
        web_search_providers: Vec::new(),
    };
    let accepted = holon_client::wire::RuntimeConfigUpdateResponse {
        ok: true,
        changed: true,
        config_file_path: "/tmp/config.json".into(),
        results: vec![holon_client::wire::RuntimeConfigUpdateResult {
            key: "model.default".into(),
            effect: holon_client::wire::RuntimeConfigUpdateEffect::AcceptedRequiresRestart,
            reason: "persisted; restart required".into(),
        }],
        runtime_surface: runtime_surface.clone(),
        reload: Default::default(),
        setup: holon_client::wire::RuntimeSetup {
            status: holon_client::wire::RuntimeSetupStatus::Blocked,
            default_model: Some("anthropic/claude-sonnet-4-6".into()),
            provider: Some("anthropic".into()),
            actions: vec!["configure_model_credential".into()],
        },
    };
    let status = onboarding_runtime_config_status("openai/gpt-5.4", &accepted);
    assert!(status.contains("via daemon config"));
    assert!(status.contains("restart/reload required"));

    let rejected = holon_client::wire::RuntimeConfigUpdateResponse {
        ok: true,
        changed: false,
        config_file_path: "/tmp/config.json".into(),
        results: vec![holon_client::wire::RuntimeConfigUpdateResult {
            key: "model.default".into(),
            effect: holon_client::wire::RuntimeConfigUpdateEffect::Rejected,
            reason: "unsupported or startup-only config key".into(),
        }],
        runtime_surface: runtime_surface.clone(),
        reload: Default::default(),
        setup: accepted.setup.clone(),
    };
    let status = onboarding_runtime_config_status("openai/gpt-5.4", &rejected);
    assert!(status.contains("rejected"));
    assert!(status.contains("unsupported"));

    let omitted = holon_client::wire::RuntimeConfigUpdateResponse {
        ok: true,
        changed: true,
        config_file_path: "/tmp/config.json".into(),
        results: Vec::new(),
        runtime_surface,
        reload: Default::default(),
        setup: accepted.setup.clone(),
    };
    let status = onboarding_runtime_config_status("openai/gpt-5.4", &omitted);
    assert!(status.contains("requested"));
    assert!(!status.contains("updated"));
}
