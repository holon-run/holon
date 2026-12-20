use super::*;

#[test]
fn parse_service_tier_flag_accepts_supported_values_and_lists_them_on_error() {
    assert!(matches!(
        parse_service_tier_flag("default"),
        Ok(crate::config::ServiceTier::Default)
    ));
    assert!(matches!(
        parse_service_tier_flag("fast"),
        Ok(crate::config::ServiceTier::Fast)
    ));
    assert!(matches!(
        parse_service_tier_flag("priority"),
        Ok(crate::config::ServiceTier::Fast)
    ));
    assert!(matches!(
        parse_service_tier_flag("ultrafast"),
        Ok(crate::config::ServiceTier::Ultrafast)
    ));
    let error = parse_service_tier_flag("bogus").expect_err("invalid tier must fail");
    assert!(error.contains("default"), "error lists 'default': {error}");
    assert!(error.contains("fast"), "error lists 'fast': {error}");
    assert!(
        error.contains("ultrafast"),
        "error lists 'ultrafast': {error}"
    );
    assert!(error.contains("clear"), "error mentions 'clear': {error}");
}

#[test]
fn resolve_effort_override_tri_state_semantics() {
    // Omitted flag keeps the current override.
    assert_eq!(
        resolve_effort_override(None, Some("xhigh")),
        (Some("xhigh".to_string()), false)
    );
    assert_eq!(resolve_effort_override(None, None), (None, false));
    // `clear` removes the override.
    assert_eq!(
        resolve_effort_override(Some("clear"), Some("xhigh")),
        (None, true)
    );
    // Any other value replaces it.
    assert_eq!(
        resolve_effort_override(Some("low"), Some("xhigh")),
        (Some("low".to_string()), false)
    );
    assert_eq!(
        resolve_effort_override(Some("medium"), None),
        (Some("medium".to_string()), false)
    );
}

#[test]
fn resolve_tier_override_tri_state_semantics() {
    use crate::config::ServiceTier;
    // Omitted flag keeps the current override.
    assert_eq!(
        resolve_tier_override(None, Some(ServiceTier::Fast)),
        Ok((Some(ServiceTier::Fast), false))
    );
    assert_eq!(resolve_tier_override(None, None), Ok((None, false)));
    // `clear` removes the override.
    assert_eq!(
        resolve_tier_override(Some("clear"), Some(ServiceTier::Fast)),
        Ok((None, true))
    );
    // Any other value replaces it (with parsing and alias support).
    assert_eq!(
        resolve_tier_override(Some("default"), Some(ServiceTier::Fast)),
        Ok((Some(ServiceTier::Default), false))
    );
    assert_eq!(
        resolve_tier_override(Some("priority"), None),
        Ok((Some(ServiceTier::Fast), false))
    );
    // Invalid values surface the parse error.
    assert!(resolve_tier_override(Some("bogus"), None).is_err());
}

#[test]
fn provider_header_commands_parse_repeated_entries_and_redact_debug() {
    let cli = Cli::try_parse_from([
        "holon",
        "config",
        "providers",
        "headers",
        "set",
        "proxy",
        "--endpoint",
        "coding",
        "--header",
        "X-Example=private-payload=tail",
        "--header",
        "X-Empty=",
    ])
    .unwrap();
    assert!(!format!("{cli:?}").contains("private-payload"));
    let Commands::Config {
        command:
            ConfigCommands::Providers {
                command:
                    ConfigProviderCommands::Headers {
                        command:
                            ConfigProviderHeaderCommands::Set {
                                endpoint, headers, ..
                            },
                    },
            },
    } = cli.command
    else {
        panic!("expected provider headers set");
    };
    assert_eq!(endpoint.as_deref(), Some("coding"));
    assert_eq!(headers, ["X-Example=private-payload=tail", "X-Empty="]);
    assert!(
        Cli::try_parse_from(["holon", "config", "providers", "headers", "set", "proxy"]).is_err()
    );
    assert!(
        Cli::try_parse_from(["holon", "config", "providers", "headers", "unset", "proxy"]).is_err()
    );
    assert!(Cli::try_parse_from([
        "holon",
        "config",
        "providers",
        "headers",
        "unset",
        "proxy",
        "--name",
        "X-Example",
        "--name",
        "X-Other",
    ])
    .is_ok());
}

fn parse_source_revision(case: &str, options: &[&str]) -> WorkItemSourceRevisionArgs {
    let cli = Cli::try_parse_from(SOURCE_REVISION.into_iter().chain(options.iter().copied()))
        .unwrap_or_else(|err| panic!("case={case}: {err}"));
    let Commands::Debug {
        command:
            DebugCommands::RuntimeDb {
                command: RuntimeDbDebugCommands::WorkItemSourceRevision(args),
            },
    } = cli.command
    else {
        panic!("case={case}: expected work-item-source-revision");
    };
    args
}

const SOURCE_REVISION: [&str; 4] = ["holon", "debug", "runtime-db", "work-item-source-revision"];

#[test]
fn work_item_source_revision_accepts_audit_and_apply_targets() {
    for (case, options, agent, item) in [
        ("audit", &[][..], None, None),
        (
            "audit agent",
            &["--agent", "agent-a"],
            Some("agent-a"),
            None,
        ),
        (
            "audit item",
            &["--work-item", "work-a"],
            None,
            Some("work-a"),
        ),
        (
            "audit both",
            &["--agent", "agent-a", "--work-item", "work-a"],
            Some("agent-a"),
            Some("work-a"),
        ),
        (
            "single",
            &["--apply", "--agent", "agent-a", "--work-item", "work-a"],
            Some("agent-a"),
            Some("work-a"),
        ),
        (
            "single no backup",
            &[
                "--apply",
                "--agent",
                "agent-a",
                "--work-item",
                "work-a",
                "--no-backup",
            ],
            Some("agent-a"),
            Some("work-a"),
        ),
        ("batch", &["--apply", "--batch"], None, None),
        (
            "batch agent",
            &["--apply", "--batch", "--agent", "agent-a"],
            Some("agent-a"),
            None,
        ),
        (
            "batch no backup",
            &["--apply", "--batch", "--no-backup"],
            None,
            None,
        ),
    ] {
        let args = parse_source_revision(case, options);
        assert_eq!(args.apply, options.contains(&"--apply"), "case={case}");
        assert_eq!(args.batch, options.contains(&"--batch"), "case={case}");
        assert_eq!(
            args.no_backup,
            options.contains(&"--no-backup"),
            "case={case}"
        );
        assert_eq!(args.agent.as_deref(), agent, "case={case}");
        assert_eq!(args.work_item.as_deref(), item, "case={case}");
        args.validate()
            .unwrap_or_else(|err| panic!("case={case}: {err}"));
    }
}

#[test]
fn work_item_source_revision_rejects_invalid_targets_at_the_right_boundary() {
    use clap::error::ErrorKind::{ArgumentConflict, MissingRequiredArgument};
    for (case, options, expected) in [
        ("no target", &["--apply"][..], MissingRequiredArgument),
        (
            "agent only",
            &["--apply", "--agent", "agent-a"],
            MissingRequiredArgument,
        ),
        ("audit no backup", &["--no-backup"], MissingRequiredArgument),
        (
            "filtered audit no backup",
            &["--no-backup", "--agent", "agent-a", "--work-item", "work-a"],
            MissingRequiredArgument,
        ),
        ("batch without apply", &["--batch"], MissingRequiredArgument),
        (
            "batch and item",
            &["--apply", "--batch", "--work-item", "work-a"],
            ArgumentConflict,
        ),
    ] {
        let err = Cli::try_parse_from(SOURCE_REVISION.into_iter().chain(options.iter().copied()))
            .expect_err(&format!("case={case}: clap must reject invalid flags"));
        assert_eq!(err.kind(), expected, "case={case}: {err}");
    }

    // The target group is satisfied; only the handler requires an agent for a single item.
    let case = "single without agent";
    let args = parse_source_revision(case, &["--apply", "--work-item", "work-a"]);
    let err = args
        .validate()
        .expect_err(&format!("case={case}: single apply needs --agent"));
    assert!(
        err.to_string().contains("requires --agent"),
        "case={case}: {err}"
    );
}

#[test]
fn workspace_list_parses_each_view_and_rejects_conflicting_options() {
    for (options, expected) in [
        (vec![], (None, false)),
        (vec!["--agent", "b"], (Some("b"), false)),
        (vec!["--all"], (None, true)),
    ] {
        let args = ["holon", "workspace", "list"].into_iter().chain(options);
        let cli = Cli::try_parse_from(args).unwrap();
        let Commands::Workspace {
            command: WorkspaceCommands::List { agent, all },
        } = cli.command
        else {
            panic!("expected workspace list");
        };
        assert_eq!((agent.as_deref(), all), expected);
    }
    let error =
        Cli::try_parse_from(["holon", "workspace", "list", "--agent", "b", "--all"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn agent_delete_archive_and_cascade_are_explicit() {
    for (case, flag, expected) in [
        ("default", None, (false, false)),
        ("archive", Some("--archive"), (true, false)),
        (
            "cascade",
            Some("--cascade-supervised-children"),
            (false, true),
        ),
        (
            "legacy cascade",
            Some("--cascade-private-children"),
            (false, true),
        ),
    ] {
        let args = ["holon", "agent", "delete", "parent", "--yes"]
            .into_iter()
            .chain(flag);
        let cli = Cli::try_parse_from(args).unwrap_or_else(|err| panic!("case={case}: {err}"));
        let Commands::Agent {
            command:
                Some(AgentCommands::Delete {
                    archive,
                    cascade_supervised_children,
                    ..
                }),
        } = cli.command
        else {
            panic!("case={case}: expected agent delete");
        };
        assert_eq!(
            (archive, cascade_supervised_children),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn tui_accepts_explicit_agent_locally_and_remotely() {
    for args in [
        vec!["holon", "tui", "--agent", "beta"],
        vec![
            "holon",
            "tui",
            "--connect",
            "https://example.test",
            "--agent",
            "beta",
        ],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(cli.command, Commands::Tui { agent: Some(id), .. } if id == "beta"));
    }
    assert!(Cli::try_parse_from(["holon", "tui", "--agent"]).is_err());
    let cli = Cli::try_parse_from(["holon", "tui"]).unwrap();
    assert!(matches!(cli.command, Commands::Tui { agent: None, .. }));
}

/// Sanity: snapshot collection must produce entries for all commands.
#[test]
fn snapshot_collection_is_not_empty() {
    let entries = collect_snapshot();
    assert!(!entries.is_empty(), "snapshot entries should not be empty");

    // Check top-level commands are present.
    let top_level: Vec<&str> = entries
        .iter()
        .filter(|e| !e.path.contains('.'))
        .map(|e| e.path.as_str())
        .collect();
    assert!(
        top_level.contains(&"context"),
        "context should be in snapshot"
    );
    assert!(
        top_level.contains(&"commands"),
        "commands should be in snapshot"
    );
    assert!(top_level.contains(&"serve"), "serve should be in snapshot");
    assert!(top_level.contains(&"run"), "run should be in snapshot");
    assert!(top_level.contains(&"agent"), "agent should be in snapshot");
}

#[test]
fn task_output_is_absent_from_metadata_and_help() {
    let entries = collect_snapshot();
    assert!(!entries.iter().any(|entry| entry.path == "task.output"));
    assert!(entries.iter().any(|entry| entry.path == "task.status"));
    let mut tree = build_command_tree();
    let task = tree.find_subcommand_mut("task").expect("task command");
    assert!(task.find_subcommand("output").is_none());
    let help = task.render_long_help().to_string();
    assert!(help.contains("status"));
    assert!(!help.contains("output"));
    assert!(Cli::try_parse_from(["holon", "task", "output", "task-old"]).is_err());
}

#[test]
fn template_catalog_and_show_parse_as_read_only_subcommands() {
    let cli = Cli::try_parse_from(["holon", "template", "catalog"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Template {
            command: TemplateCommands::Catalog
        }
    ));

    let cli =
        Cli::try_parse_from(["holon", "template", "show", "user_global:code-reviewer"]).unwrap();
    let Commands::Template {
        command: TemplateCommands::Show { catalog_id },
    } = cli.command
    else {
        panic!("expected template show command");
    };
    assert_eq!(catalog_id, "user_global:code-reviewer");

    // `show` requires exactly one catalog id.
    assert!(Cli::try_parse_from(["holon", "template", "show"]).is_err());
    assert!(Cli::try_parse_from(["holon", "template", "show", "a", "b"]).is_err());

    let entries = collect_snapshot();
    assert!(entries.iter().any(|entry| entry.path == "template.catalog"));
    assert!(entries.iter().any(|entry| entry.path == "template.show"));
}
