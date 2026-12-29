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

#[test]
fn batch_deletion_repair_filter_matches_serialized_multi_word_enums_case_insensitively() {
    let now = chrono::Utc::now();
    let base_job = |deletion_id: &str,
                    agent_id: &str,
                    phase: holon::types::AgentDeletionPhase|
     -> holon::types::AgentDeletionJob {
        serde_json::from_value(serde_json::json!({
            "deletion_id": deletion_id,
            "agent_id": agent_id,
            "status": "pending",
            "phase": phase,
            "requested_by": "operator",
            "expected_identity_revision": 1,
            "attempts": 1,
            "created_at": now,
            "updated_at": now,
        }))
        .expect("valid base AgentDeletionJob fixture")
    };

    let mut job = base_job(
        "del-filter-1",
        "agent-a",
        holon::types::AgentDeletionPhase::Index,
    );
    job.park_for_attention(
        holon::types::AgentDeletionFailureKind::TerminalInvariant,
        "opaque blocker text without enum names".into(),
        now,
    );
    assert_eq!(
        job.required_input,
        Some(holon::types::AgentDeletionRequiredInput::OwnershipResolution)
    );
    assert_eq!(
        job.failure_kind,
        Some(holon::types::AgentDeletionFailureKind::TerminalInvariant)
    );

    let matches = |raw_filter: &str, target: &holon::types::AgentDeletionJob| {
        let needle = raw_filter.to_ascii_lowercase();
        batch_deletion_repair_matches_filter(target, &needle)
    };

    // Match solely via `required_input` (`ownership_resolution`) across lowercase,
    // uppercase, mixed case, and underscore-spanning substrings.
    assert!(matches("ownership_resolution", &job));
    assert!(matches("OWNERSHIP_RESOLUTION", &job));
    assert!(matches("Ownership_Resolution", &job));
    assert!(matches("ship_res", &job));

    // Match solely via `failure_kind` (`terminal_invariant`).
    assert!(matches("terminal_invariant", &job));
    assert!(matches("TERMINAL_INVARIANT", &job));
    assert!(matches("Terminal_Invariant", &job));
    assert!(matches("nal_inv", &job));

    // Rust Debug names without underscores must not replace public snake_case serialization.
    assert!(!matches("ownershipresolution", &job));
    assert!(!matches("terminalinvariant", &job));
    assert!(!matches("abandon_decision", &job));

    // Also verify `Quarantined` multi-word enums (`retry_budget_exhausted`, `retry_quarantined`).
    let mut q_job = base_job(
        "del-filter-2",
        "agent-b",
        holon::types::AgentDeletionPhase::Home,
    );
    q_job.quarantine_force_delete(
        holon::types::AgentDeletionFailureKind::RetryBudgetExhausted,
        "opaque io error".into(),
        now,
        Some(true),
    );
    assert!(matches("retry_budget_exhausted", &q_job));
    assert!(matches("Retry_Budget_Exhausted", &q_job));
    assert!(matches("retry_quarantined", &q_job));
    assert!(matches("RETRY_QUARANTINED", &q_job));
}
