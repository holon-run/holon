use holon_domain::runtime_ref::RuntimeRef;

#[test]
fn runtime_ref_accepts_supported_namespaces() {
    for source_ref in [
        "agent_memory:self",
        "workspace_profile:ws-123",
        "brief:abc",
        "message:msg_123",
        "turn:turn_123",
        "episode:ep_123",
        "work_item:work_123",
        "task:task_123",
        "tool_execution:tool-123:cmd",
        "tool_execution:tool-123:stdout",
        "tool_execution:tool-123:stderr",
        "tool_execution:tool-123:output",
        "tool_execution:tool-123:batch_item:2:cmd",
        "tool_execution:tool-123:batch_item:2:stdout",
        "tool_execution:tool-123:batch_item:2:stderr",
        "tool_execution:tool-123:batch_item:2:output",
    ] {
        assert_eq!(
            RuntimeRef::parse(source_ref).unwrap().source_ref(),
            source_ref
        );
    }
}

#[test]
fn canonical_namespaced_record_ids_preserve_the_exact_source_identity() {
    for (source_ref, expected) in [
        (
            "turn:turn:agent-message-wait:task_123",
            RuntimeRef::Turn {
                id: "turn:agent-message-wait:task_123".into(),
            },
        ),
        (
            "message:message:agent-message-wait:task_123",
            RuntimeRef::Message {
                id: "message:agent-message-wait:task_123".into(),
            },
        ),
        (
            "message:message:task-restart:task_123",
            RuntimeRef::Message {
                id: "message:task-restart:task_123".into(),
            },
        ),
        (
            "message:agent_bootstrap_message:child_123",
            RuntimeRef::Message {
                id: "agent_bootstrap_message:child_123".into(),
            },
        ),
    ] {
        let parsed = RuntimeRef::parse(source_ref).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.source_ref(), source_ref);
    }
}

#[test]
fn runtime_ref_rejects_paths_urls_and_unknown_prefixes() {
    for source_ref in [
        "/Users/jolestar/.agents/skills/agentinbox/SKILL.md",
        "skill:/Users/jolestar/.agents/skills/agentinbox/SKILL.md",
        "skill.md:/Users/jolestar/.agents/skills/agentinbox/SKILL.md",
        "agentinbox:///SKILL.md",
        "memory:invalid-ref-123",
        "brief:/Users/jolestar/project/README.md",
        "brief:https://example.com/memory",
        "turn:../ledger/turn-1",
        "turn:turn:../ledger/turn-1",
        "turn:turn:..:turn-1",
        "turn:turn:.:turn-1",
        "turn:turn::turn-1",
        "turn::turn-1",
        "turn:turn:turn-1:",
        "message:message:https://example.com/input",
        "message:message:C:\\input",
        "turn:turn:turn-1?raw=true",
        "turn:turn:turn-1#fragment",
        "turn:turn:%2Fledger",
        "agent_memory:namespace:name",
        "workspace_profile:namespace:workspace",
        "episode:../ledger/episode-1",
        "work_item:work_123?raw=true",
        "tool_execution:tool-123",
        "tool_execution:tool-123:batch_item:0:cmd",
        "tool_execution:tool-123:batch_item:02:cmd",
        "tool_execution:tool-123:batch_item:abc:cmd",
        "tool_execution:tool-123:batch_item:2",
        "tool_execution:tool-123:batch_item:2:artifact",
        "tool_execution:tool-123:artifact",
    ] {
        assert!(
            RuntimeRef::parse(source_ref).is_err(),
            "{source_ref} should be invalid"
        );
    }
}
