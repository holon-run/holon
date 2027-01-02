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
fn curated_memory_refs_round_trip_only_canonical_selectors() {
    for suffix in [
        "release-channels",
        "a_3:preamble",
        "0:body:part_1",
        "self:sec_0123456789abcdef",
        "operator:sec_0123456789abcdef_fedcba9876543210:part_27",
    ] {
        let value = format!("agent_memory:{suffix}");
        assert_eq!(RuntimeRef::parse(&value).unwrap().source_ref(), value);
    }
    assert!(RuntimeRef::parse(&format!("agent_memory:{}", "x".repeat(64))).is_ok());
    for suffix in [
        "",
        ".hidden",
        "_self",
        "-operator",
        "general.md",
        "a/b",
        "../self",
        "Self",
        "2026-01",
        "2026-02-19-log",
        "中文",
        "t:",
        "t:unknown",
        "t:part_1",
        "t:sec_0123456789ABCDEF",
        "t:sec_123",
        "t:sec_0123456789abcdef_2",
        "t:sec_0123456789abcdef_fedcba9876543210_2",
        "t:body:part_01",
        "t:body:part_0",
        "t:preamble:part_+1",
        "t:body:part_2:",
        "t:body:part_18446744073709551616",
        &"x".repeat(65),
    ] {
        assert!(
            RuntimeRef::parse(&format!("agent_memory:{suffix}")).is_err(),
            "{suffix}"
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
