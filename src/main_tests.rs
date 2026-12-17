use super::tests::{assert_cli_rejected, parse_cli};
use super::*;

#[test]
fn memory_command_flag_rules() {
    let prefix = &["holon", "memory"];
    let parse = |case, args: &[&str]| parse_cli(case, prefix, args);

    let Commands::Memory {
        command:
            MemoryCommands::Search {
                query,
                limit,
                include_all_workspaces,
                agent,
                types,
                output,
            },
    } = parse("search_defaults", &["search", "hello"])
    else {
        panic!("case=search_defaults");
    };
    assert_eq!(query, "hello", "case=search_defaults");
    assert_eq!(limit, None, "case=search_defaults");
    assert!(!include_all_workspaces, "case=search_defaults");
    assert!(agent.is_empty(), "case=search_defaults");
    assert!(types.is_empty(), "case=search_defaults");
    assert_eq!(output, MemoryOutputFormat::Auto, "case=search_defaults");

    let Commands::Memory {
        command:
            MemoryCommands::Search {
                query,
                limit,
                include_all_workspaces,
                agent,
                types,
                output,
            },
    } = parse(
        "search_flags",
        &[
            "search",
            "hello",
            "--limit",
            "5",
            "--include-all-workspaces",
            "--agent",
            "alpha",
            "--agent",
            "beta",
            "--type",
            "message",
            "--type",
            "brief",
            "--output",
            "json",
        ],
    )
    else {
        panic!("case=search_flags");
    };
    assert_eq!(query, "hello", "case=search_flags");
    assert_eq!(limit, Some(5), "case=search_flags");
    assert!(include_all_workspaces, "case=search_flags");
    assert_eq!(agent, vec!["alpha", "beta"], "case=search_flags");
    assert_eq!(types, vec!["message", "brief"], "case=search_flags");
    assert_eq!(output, MemoryOutputFormat::Json, "case=search_flags");

    let Commands::Memory {
        command:
            MemoryCommands::Get {
                source_ref,
                agent,
                max_chars,
                output,
            },
    } = parse(
        "get_flags",
        &[
            "get",
            "agent_memory:self",
            "--agent",
            "alpha",
            "--max-chars",
            "50000",
            "--output",
            "text",
        ],
    )
    else {
        panic!("case=get_flags");
    };
    assert_eq!(source_ref, "agent_memory:self", "case=get_flags");
    assert_eq!(agent.as_deref(), Some("alpha"), "case=get_flags");
    assert_eq!(max_chars, Some(50_000), "case=get_flags");
    assert_eq!(output, MemoryOutputFormat::Text, "case=get_flags");
    assert!(matches!(
        parse("get_min", &["get", "agent_memory:self", "--max-chars", "1"]),
        Commands::Memory {
            command: MemoryCommands::Get {
                max_chars: Some(1),
                ..
            }
        }
    ));
    assert_cli_rejected(
        prefix,
        &[
            ("missing query", &["search"]),
            ("missing source_ref", &["get"]),
            (
                "unknown all-agents flag",
                &["search", "hello", "--all-agents"],
            ),
            ("invalid output", &["search", "hello", "--output", "yaml"]),
            (
                "zero max-chars",
                &["get", "agent_memory:self", "--max-chars", "0"],
            ),
            (
                "max-chars above max",
                &["get", "agent_memory:self", "--max-chars", "50001"],
            ),
        ],
    );
}

#[test]
fn memory_search_agent_scope_resolution_preserves_caller_defaults() {
    assert_eq!(resolve_memory_search_agent_ids(None, &[]), None);
    assert_eq!(
        resolve_memory_search_agent_ids(Some("caller"), &[]),
        Some(vec!["caller".to_string()])
    );
    assert_eq!(
        resolve_memory_search_agent_ids(Some("caller"), &["target".into()]),
        Some(vec!["target".to_string()])
    );
    assert_eq!(
        resolve_memory_search_agent_ids(None, &["target".into()]),
        Some(vec!["target".to_string()])
    );
}

#[test]
fn workspace_selector_requires_exactly_one() {
    assert!(ensure_exactly_one_selector("workspace switch", &[true, false, false]).is_ok());
    assert!(ensure_exactly_one_selector("workspace switch", &[false, true, false]).is_ok());
    assert!(ensure_exactly_one_selector("workspace switch", &[false, false, true]).is_ok());
}

#[test]
fn workspace_selector_rejects_zero_and_multiple() {
    let none = ensure_exactly_one_selector("workspace switch", &[false, false, false])
        .unwrap_err()
        .to_string();
    assert!(none.contains("exactly one selector"), "{none}");
    let multiple =
        ensure_exactly_one_selector("worktree remove", &[true, true, false, false, false])
            .unwrap_err()
            .to_string();
    assert!(multiple.contains("exactly one selector"), "{multiple}");
}
