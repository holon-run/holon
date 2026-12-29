use super::*;

#[test]
fn deletion_repair_preserves_sealed_id_confirmation_and_finalize_evidence() {
    let args = ["holon", "agent", "deletion-repair", "sealed", "--json"];
    let inspect = Cli::try_parse_from(args).unwrap();
    assert!(matches!(
        inspect.command,
        Commands::Agent {
            command: Some(AgentCommands::DeletionRepair {
                apply: false,
                confirmation_token: None,
                ..
            })
        }
    ));
    let apply = Cli::try_parse_from(args.into_iter().chain([
        "--apply",
        "--observed-phase",
        "finalize",
        "--expected-incarnation",
        "4",
        "--deletion-id",
        "original",
        "--identity-revision",
        "7",
        "--job-revision",
        "9",
        "--evidence-revision",
        "11",
        "--evidence-hash",
        "snapshot",
        "--confirmation-token",
        "deleted_cleanup_repair:opaque",
    ]))
    .unwrap();
    assert!(matches!(apply.command, Commands::Agent {
        command: Some(AgentCommands::DeletionRepair {
            agent_id: Some(ref agent),
            all_stopped: false,
            apply:true, observed_phase:Some(phase), expected_incarnation:Some(4),
            deletion_id:Some(id), identity_revision:Some(7),job_revision:Some(9),
            evidence_revision:Some(11), evidence_hash:Some(hash),confirmation_token:Some(token),
            ..
        })
    } if agent == "sealed" && phase=="finalize" && id=="original" && hash=="snapshot" && token=="deleted_cleanup_repair:opaque"));

    // Batch `--all-stopped` dry-run and `--apply --confirmation-token` parsing & mutual exclusion
    let batch_dry = Cli::try_parse_from([
        "holon",
        "agent",
        "deletion-repair",
        "--all-stopped",
        "--reason-filter",
        "cleanup proof",
        "--json",
    ])
    .unwrap();
    assert!(matches!(
        batch_dry.command,
        Commands::Agent {
            command: Some(AgentCommands::DeletionRepair {
                agent_id: None,
                all_stopped: true,
                reason_filter: Some(ref filter),
                apply: false,
                confirmation_token: None,
                ..
            })
        } if filter == "cleanup proof"
    ));

    let batch_apply = Cli::try_parse_from([
        "holon",
        "agent",
        "deletion-repair",
        "--all-stopped",
        "--apply",
        "--confirmation-token",
        "batch_deletion_repair:3:deadbeef",
    ])
    .unwrap();
    assert!(matches!(
        batch_apply.command,
        Commands::Agent {
            command: Some(AgentCommands::DeletionRepair {
                agent_id: None,
                all_stopped: true,
                apply: true,
                confirmation_token: Some(ref token),
                ..
            })
        } if token == "batch_deletion_repair:3:deadbeef"
    ));

    assert!(Cli::try_parse_from(["holon", "agent", "deletion-repair"]).is_err());
    assert!(
        Cli::try_parse_from(["holon", "agent", "deletion-repair", "a", "--all-stopped"]).is_err()
    );
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "deletion-repair",
        "a",
        "--reason-filter",
        "finalize",
    ])
    .is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "deletion-repair",
        "--all-stopped",
        "--evidence-hash",
        "abc",
    ])
    .is_err());
}

#[test]
fn agent_send_invoke_enqueue_parse_flags_and_reject_invalid_combinations() {
    // `holon agent send`
    let cli = Cli::try_parse_from([
        "holon",
        "agent",
        "send",
        "peer-b",
        "hello",
        "--from",
        "peer-a",
        "--forward",
        "--reply-context-id",
        "msg_1",
        "--correlation-id",
        "corr_1",
        "--idempotency-key",
        "idem_1",
        "--output",
        "text",
    ])
    .unwrap();
    let Commands::Agent {
        command:
            Some(AgentCommands::Send {
                target_agent_id,
                message,
                stdin,
                from,
                forward,
                reply_context_id,
                correlation_id,
                idempotency_key,
                output,
            }),
    } = cli.command
    else {
        panic!("expected agent send");
    };
    assert_eq!(target_agent_id, "peer-b");
    assert_eq!(message.as_deref(), Some("hello"));
    assert!(!stdin);
    assert_eq!(from.as_deref(), Some("peer-a"));
    assert!(forward);
    assert_eq!(reply_context_id.as_deref(), Some("msg_1"));
    assert_eq!(correlation_id.as_deref(), Some("corr_1"));
    assert_eq!(idempotency_key.as_deref(), Some("idem_1"));
    assert_eq!(output, AgentOutputFormat::Text);

    // `send` accepts --stdin without positional message, rejects neither or both, rejects escalation flags.
    assert!(Cli::try_parse_from(["holon", "agent", "send", "peer-b", "--stdin"]).is_ok());
    assert!(Cli::try_parse_from(["holon", "agent", "send", "peer-b"]).is_err());
    assert!(Cli::try_parse_from(["holon", "agent", "send", "peer-b", "hi", "--stdin"]).is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "send",
        "peer-b",
        "hi",
        "--authority-class",
        "operator-instruction",
    ])
    .is_err());

    // `holon agent invoke` existing agent
    let cli = Cli::try_parse_from([
        "holon",
        "agent",
        "invoke",
        "--agent",
        "peer-b",
        "check status",
        "--from",
        "peer-a",
        "--reply-timeout-ms",
        "5000",
        "--output",
        "json",
    ])
    .unwrap();
    let Commands::Agent {
        command:
            Some(AgentCommands::Invoke {
                message,
                stdin,
                from,
                agent,
                new_subagent,
                reply_timeout_ms,
                output,
                ..
            }),
    } = cli.command
    else {
        panic!("expected agent invoke");
    };
    assert_eq!(message.as_deref(), Some("check status"));
    assert!(!stdin);
    assert_eq!(from.as_deref(), Some("peer-a"));
    assert_eq!(agent.as_deref(), Some("peer-b"));
    assert!(!new_subagent);
    assert_eq!(reply_timeout_ms, Some(5000));
    assert_eq!(output, AgentOutputFormat::Json);

    // `holon agent invoke` new subagent with ACP driver options
    let cli = Cli::try_parse_from([
        "holon",
        "agent",
        "invoke",
        "--new-subagent",
        "--stdin",
        "--template",
        "developer",
        "--name",
        "worker-1",
        "--workspace-mode",
        "worktree",
        "--driver",
        "acp",
        "--acp-profile",
        "antigravity",
        "--acp-role",
        "reviewer",
        "--acp-model",
        "gemini-4",
    ])
    .unwrap();
    let Commands::Agent {
        command:
            Some(AgentCommands::Invoke {
                message,
                stdin,
                agent,
                new_subagent,
                template,
                name,
                workspace_mode,
                driver,
                acp_profile,
                acp_role,
                acp_model,
                output,
                ..
            }),
    } = cli.command
    else {
        panic!("expected agent invoke new_subagent");
    };
    assert!(message.is_none());
    assert!(stdin);
    assert!(agent.is_none());
    assert!(new_subagent);
    assert_eq!(template.as_deref(), Some("developer"));
    assert_eq!(name.as_deref(), Some("worker-1"));
    assert_eq!(workspace_mode, Some(AgentWorkspaceModeArg::Worktree));
    assert_eq!(driver, Some(AgentDriverArg::Acp));
    assert_eq!(acp_profile.as_deref(), Some("antigravity"));
    assert_eq!(acp_role.as_deref(), Some("reviewer"));
    assert_eq!(acp_model.as_deref(), Some("gemini-4"));
    assert_eq!(output, AgentOutputFormat::Auto);

    // Mutual exclusion & target requirements for `invoke`
    assert!(Cli::try_parse_from(["holon", "agent", "invoke", "hi"]).is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "invoke",
        "--agent",
        "peer-b",
        "--new-subagent",
        "hi",
    ])
    .is_err());
    assert!(Cli::try_parse_from([
        "holon", "agent", "invoke", "--agent", "peer-b", "--driver", "acp", "hi",
    ])
    .is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "invoke",
        "--new-subagent",
        "--reply-timeout-ms",
        "1000",
        "hi",
    ])
    .is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "invoke",
        "--agent",
        "peer-b",
        "hi",
        "--trust",
        "operator-instruction",
    ])
    .is_err());

    // `holon agent enqueue`
    let cli = Cli::try_parse_from([
        "holon",
        "agent",
        "enqueue",
        "check ci",
        "--agent",
        "peer-b",
        "--priority",
        "background",
        "--output",
        "text",
    ])
    .unwrap();
    let Commands::Agent {
        command:
            Some(AgentCommands::Enqueue {
                text,
                stdin,
                agent,
                priority,
                output,
            }),
    } = cli.command
    else {
        panic!("expected agent enqueue");
    };
    assert_eq!(text.as_deref(), Some("check ci"));
    assert!(!stdin);
    assert_eq!(agent.as_deref(), Some("peer-b"));
    assert_eq!(priority, AgentEnqueuePriorityArg::Background);
    assert_eq!(output, AgentOutputFormat::Text);

    assert!(Cli::try_parse_from(["holon", "agent", "enqueue", "--stdin"]).is_ok());
    assert!(Cli::try_parse_from(["holon", "agent", "enqueue"]).is_err());
    assert!(Cli::try_parse_from(["holon", "agent", "enqueue", "hi", "--stdin"]).is_err());
    assert!(Cli::try_parse_from([
        "holon",
        "agent",
        "enqueue",
        "hi",
        "--authority-class",
        "operator-instruction",
    ])
    .is_err());

    let entries = collect_snapshot();
    assert!(entries.iter().any(|entry| entry.path == "agent.send"));
    assert!(entries.iter().any(|entry| entry.path == "agent.invoke"));
    assert!(entries.iter().any(|entry| entry.path == "agent.enqueue"));
    assert!(entries.iter().any(|entry| entry.path == "agent.list"));
    assert!(entries.iter().any(|entry| entry.path == "agent.tree"));
    assert!(!entries.iter().any(|entry| entry.path == "agent.subagents"));
}

#[test]
fn agent_list_filters_and_tree_parse_and_help_distinguish_lineage_from_supervision() {
    let cli = Cli::try_parse_from([
        "holon",
        "agent",
        "list",
        "--parent",
        "creator-a",
        "--supervisor",
        "self",
        "--all",
        "--output",
        "text",
    ])
    .unwrap();
    let Commands::Agent {
        command:
            Some(AgentCommands::List {
                parent,
                supervisor,
                all,
                output,
            }),
    } = cli.command
    else {
        panic!("expected agent list");
    };
    assert_eq!(parent.as_deref(), Some("creator-a"));
    assert_eq!(supervisor.as_deref(), Some("self"));
    assert!(all);
    assert_eq!(output, AgentOutputFormat::Text);

    let cli = Cli::try_parse_from(["holon", "agent", "tree", "--output", "text"]).unwrap();
    let Commands::Agent {
        command: Some(AgentCommands::Tree { output }),
    } = cli.command
    else {
        panic!("expected agent tree");
    };
    assert_eq!(output, AgentOutputFormat::Text);

    let cli = Cli::try_parse_from(["holon", "--json", "agent", "tree"]).unwrap();
    assert!(cli.json);

    // No standalone `agent subagents` public command.
    assert!(Cli::try_parse_from(["holon", "agent", "subagents"]).is_err());

    let mut cmd = Cli::command();
    let agent = cmd.find_subcommand_mut("agent").expect("agent subcommand");
    let list_help = agent
        .find_subcommand_mut("list")
        .expect("agent list subcommand")
        .render_long_help()
        .to_string();
    assert!(
        list_help.contains("lineage")
            && list_help.contains("--supervisor")
            && list_help.contains("--all"),
        "unexpected list help: {list_help}"
    );
    let tree_help = agent
        .find_subcommand_mut("tree")
        .expect("agent tree subcommand")
        .render_long_help()
        .to_string();
    assert!(
        tree_help.contains("operator mode only") && tree_help.contains("lineage"),
        "unexpected tree help: {tree_help}"
    );
    let send_help = agent
        .find_subcommand_mut("send")
        .expect("agent send subcommand")
        .render_long_help()
        .to_string();
    assert!(
        send_help.contains("local: defaults to caller, required outside agent mode")
            && send_help.contains("remote: omit for a cross-node message")
            && !send_help.contains("configured default agent in operator mode"),
        "unexpected send help: {send_help}"
    );
    let invoke_help = agent
        .find_subcommand_mut("invoke")
        .expect("agent invoke subcommand")
        .render_long_help()
        .to_string();
    assert!(
        invoke_help.contains("local: defaults to caller, required outside agent mode")
            && invoke_help.contains("remote: omit for a cross-node invocation")
            && !invoke_help.contains("configured default agent in operator mode"),
        "unexpected invoke help: {invoke_help}"
    );
}
