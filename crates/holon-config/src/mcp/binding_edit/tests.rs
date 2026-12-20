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
fn upsert_is_incremental_for_tools_and_replaces_only_the_named_event() {
    let mut config = config();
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
    for _ in 0..2 {
        config
            .upsert_binding(
                "agent",
                "plugin",
                &["second".into()],
                &[event("new", "stream")],
            )
            .unwrap();
    }
    let binding = &config.bindings[0];
    assert_eq!(binding.tools, ["first", "second"]);
    assert_eq!(binding.events, [other, event("new", "stream")]);
}

#[test]
fn overlapping_or_missing_revoke_is_atomic_and_clear_prunes_empty_grants() {
    let mut config = config();
    config
        .upsert_binding("agent", "plugin", &["*".into()], &[event("one", "stream")])
        .unwrap();
    config
        .upsert_binding("*", "plugin", &["second".into()], &[])
        .unwrap();
    let before = config.clone();
    assert!(config
        .remove_binding("agent", "plugin", &["*".into()], &[])
        .is_err());
    assert!(config
        .remove_binding("agent", "plugin", &[], &["event.missing".into()])
        .is_err());
    assert!(config.remove_binding("*", "plugin", &[], &[]).is_err());
    assert_eq!(config, before);

    // The bindings cover each other until the operator narrows one of them
    // in the config. Neither revoke should report a partial success.
    config.bindings[0].tools = vec!["first".into()];
    config.remove_binding("*", "plugin", &[], &[]).unwrap();
    config
        .remove_binding("agent", "plugin", &["*".into()], &[])
        .unwrap();
    assert!(config.bindings[0].tools.is_empty());
    config
        .remove_binding("agent", "plugin", &[], &["event.sample".into()])
        .unwrap();
    assert!(config.bindings.is_empty());
}

#[test]
fn event_remove_honors_wildcard_coverage_regardless_of_advisory_hints() {
    for with_hint in [true, false] {
        let mut config = config();
        config
            .upsert_binding("agent", "plugin", &[], &[event("one", "stream")])
            .unwrap();
        let mut wildcard = event("other", "stream");
        if !with_hint {
            wildcard.allowed_arguments.clear();
        }
        config
            .upsert_binding("*", "plugin", &[], &[wildcard])
            .unwrap();

        let err = config
            .remove_binding("agent", "plugin", &[], &["event.sample".into()])
            .expect_err("wildcard grant still covers the event");
        assert!(err.to_string().contains("remain covered"));
        assert_eq!(config.bindings.len(), 2);

        // Coverage is mode-based: once the wildcard grant no longer
        // allows the stream delivery mode, the revoke can proceed.
        config.bindings[1].events[0].allowed_delivery = vec!["poll".into()];
        config
            .remove_binding("agent", "plugin", &[], &["event.sample".into()])
            .unwrap();
    }
}
