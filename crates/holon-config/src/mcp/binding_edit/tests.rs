use super::*;
use serde_json::json;

fn config() -> ConnectorConfigFile {
    let mut config = ConnectorConfigFile::default();
    config.instances.insert(
        "plugin".into(),
        serde_json::from_value(json!({"transport": "stdio", "program": "mock"})).unwrap(),
    );
    config
}

fn event(scope: &str, delivery: &str) -> McpEventBindingConfigFile {
    McpEventBindingConfigFile {
        event_name: "event.sample".into(),
        allowed_arguments: BTreeMap::from([("scope".into(), json!(scope))]),
        allowed_delivery: vec![delivery.into()],
    }
}

#[test]
fn upsert_grants_canonical_connector_wide_access_and_preserves_legacy_bindings() {
    let mut config = config();
    config.bindings.push(ConnectorBindingConfigFile {
        agent_id: "legacy-agent".into(),
        connector_id: "plugin".into(),
        tools: vec!["legacy_tool".into()],
        events: Vec::new(),
    });
    let mut other = event("other", "stream");
    other.event_name = "event.other".into();
    config
        .upsert_binding(
            "agent",
            "plugin",
            &["first".into()],
            &[event("old", "poll"), other.clone()],
        )
        .unwrap();
    // Repeated upsert with empty tools/events is idempotent.
    config.upsert_binding("agent", "plugin", &[], &[]).unwrap();
    assert_eq!(
        config.access,
        Some(vec![
            ConnectorAccessConfigFile {
                agent_id: "agent".into(),
                connector_id: "plugin".into(),
            },
            ConnectorAccessConfigFile {
                agent_id: "legacy-agent".into(),
                connector_id: "plugin".into(),
            },
        ])
    );
    // Legacy bindings are retained on disk for rollback compatibility.
    assert_eq!(config.bindings.len(), 1);
    assert_eq!(config.bindings[0].agent_id, "legacy-agent");
}

#[test]
fn remove_rejects_partial_scopes_and_honors_wildcard_coverage_protection() {
    let mut config = config();
    config.upsert_binding("agent", "plugin", &[], &[]).unwrap();
    config.upsert_binding("*", "plugin", &[], &[]).unwrap();
    let before = config.clone();

    // Partial tool/event revocation is rejected with clear connector-wide guidance.
    let err = config
        .remove_binding("agent", "plugin", &["*".into()], &[])
        .unwrap_err();
    assert!(err.to_string().contains("connector-wide"));
    let err = config
        .remove_binding("agent", "plugin", &[], &["event.sample".into()])
        .unwrap_err();
    assert!(err.to_string().contains("connector-wide"));

    // Direct revoke fails while wildcard access still covers the agent.
    let err = config
        .remove_binding("agent", "plugin", &[], &[])
        .unwrap_err();
    assert!(err.to_string().contains("wildcard"));
    assert_eq!(config, before);

    // Removing wildcard first succeeds, then removing direct succeeds and leaves access = Some([]).
    config.remove_binding("*", "plugin", &[], &[]).unwrap();
    config.remove_binding("agent", "plugin", &[], &[]).unwrap();
    assert_eq!(config.access, Some(Vec::new()));
}

#[test]
fn revoking_legacy_migrated_access_leaves_empty_canonical_access_without_readmitting() {
    let mut config = config();
    config.bindings.push(ConnectorBindingConfigFile {
        agent_id: "agent".into(),
        connector_id: "plugin".into(),
        tools: vec!["tool_a".into()],
        events: vec![event("one", "stream")],
    });
    assert!(config.has_connector_access("agent", "plugin"));

    config.remove_binding("agent", "plugin", &[], &[]).unwrap();
    assert_eq!(config.access, Some(Vec::new()));
    assert_eq!(config.bindings.len(), 1);
    assert!(!config.has_connector_access("agent", "plugin"));
}
