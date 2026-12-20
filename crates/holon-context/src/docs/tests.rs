use super::*;

#[test]
fn agents_topic_documents_acp_harness_subagents() {
    let topic = get_doc_topic("agents").expect("agents topic");
    for required in [
        "ACP / External Harness Subagents",
        "`agy`",
        "antigravity",
        "`agy acp`",
        "`execution_driver`",
        "InvokeAgent",
        "CreateAgent",
        "provider@endpoint/model",
        "strictly validated by the harness",
        "instead of falling back to another model",
        "`acp_model` view (`choices`, `current_model`, `source`)",
        "Web GUI",
    ] {
        assert!(topic.content.contains(required), "missing {required:?}");
    }
    assert!(DOCS_TOPICS.iter().any(|topic| topic.slug == "agents"));
}

#[test]
fn agents_topic_documents_invoke_agent_lifecycle() {
    let topic = get_doc_topic("agents").expect("agents topic");
    for required in [
        "InvokeAgent Surface and Task Handles",
        "target.kind=existing_agent",
        "target.kind=new_subagent",
        "initial_input_delivery",
        "WaitFor(wake=task_result",
        "TaskInput",
        "safe_to_redispatch",
        "DeleteAgent",
        "holon docs agents",
    ] {
        assert!(topic.content.contains(required), "missing {required:?}");
    }
}

#[test]
fn test_all_embedded_doc_topics_resolve_and_are_non_empty() {
    let expected = [
        "cli",
        "skills",
        "apps",
        "agents",
        "workspace",
        "agent-home",
        "models",
    ];
    assert_eq!(
        DOCS_TOPICS.iter().map(|t| t.slug).collect::<Vec<_>>(),
        expected
    );
    for slug in expected {
        let topic = get_doc_topic(slug).unwrap_or_else(|| panic!("missing {slug}"));
        assert!(!topic.title.trim().is_empty());
        assert!(!topic.summary.trim().is_empty());
        assert!(!topic.content.trim().is_empty());
    }
    assert_eq!(
        get_doc_topic("agent_home").map(|t| t.slug),
        Some("agent-home")
    );
    assert!(get_doc_topic("unknown-topic").is_none());
}
