use super::*;
use holon_config::{
    ConnectorAccessConfigFile, ConnectorBindingConfigFile, ConnectorInstanceConfigFile,
    ConnectorTransportConfigFile, McpEventBindingConfigFile,
};
use serde_json::json;
use std::collections::BTreeMap;

const ID: &str = "catalog";

fn installation() -> ConnectorInstanceConfigFile {
    ConnectorInstanceConfigFile {
        enabled: true,
        description: Some("Test catalog".into()),
        transport: ConnectorTransportConfigFile::Stdio {
            program: "probe-mcp".into(),
            args: vec![],
        },
        credential_profile: None,
        env: BTreeMap::new(),
        min_poll_interval_ms: None,
        connect_timeout_ms: None,
        request_timeout_ms: None,
        close_timeout_ms: None,
        idle_ttl_secs: None,
        session_scope: None,
        poll_scope: None,
        exclusive_keys: vec![],
    }
}

fn legacy_grant(agent: &str, tools: &[&str], events: &[&str]) -> ConnectorBindingConfigFile {
    ConnectorBindingConfigFile {
        agent_id: agent.into(),
        connector_id: ID.into(),
        tools: tools.iter().map(|name| (*name).into()).collect(),
        events: events
            .iter()
            .map(|name| McpEventBindingConfigFile {
                event_name: (*name).into(),
                allowed_arguments: BTreeMap::new(),
                allowed_delivery: vec![],
            })
            .collect(),
    }
}

fn canonical_config(agents: &[&str]) -> ConnectorConfigFile {
    ConnectorConfigFile {
        instances: BTreeMap::from([(ID.into(), installation())]),
        access: Some(
            agents
                .iter()
                .map(|agent| ConnectorAccessConfigFile {
                    agent_id: (*agent).into(),
                    connector_id: ID.into(),
                })
                .collect(),
        ),
        bindings: Vec::new(),
    }
}

fn legacy_config(bindings: Vec<ConnectorBindingConfigFile>) -> ConnectorConfigFile {
    ConnectorConfigFile {
        instances: BTreeMap::from([(ID.into(), installation())]),
        access: None,
        bindings,
    }
}

fn write_manifest(home: &Path, tools: &[&str], events: &[&str], events_state: &str) {
    let entries = |names: &[&str]| {
        names
            .iter()
            .map(|name| json!({ "name": name, "file": format!("{}.json", name.replace('.', "-")) }))
            .collect::<Vec<_>>()
    };
    let dir = home.join(CATALOG_ROOT).join(ID);
    fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "connector_id": ID,
        "transport": "stdio",
        "server_info": { "name": "probe", "version": "1.0" },
        "tools": entries(tools),
        "events": entries(events),
        "events_state": events_state,
        "tools_digest": "test",
    });
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

fn twelve_tools() -> Vec<String> {
    (1..=12).map(|i| format!("tool_{i:02}")).collect()
}

fn render(
    home: &Path,
    agent_home: &Path,
    agent_id: &str,
    config: &ConnectorConfigFile,
    has_shell: bool,
) -> Option<String> {
    super::render(home, agent_home, agent_id, has_shell, || config.clone())
}

#[test]
fn config_is_loaded_under_only_the_target_agents_index_lock() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let same = scoped_index_lock_file(home.path(), "agent-a").unwrap();
    let other = scoped_index_lock_file(home.path(), "agent-b").unwrap();
    let result = super::render(home.path(), agent_home.path(), "agent-a", true, || {
        let error = fs2::FileExt::try_lock_exclusive(&same).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            fs2::lock_contended_error().raw_os_error()
        );
        fs2::FileExt::try_lock_exclusive(&other).unwrap();
        ConnectorConfigFile::default()
    });
    assert!(result.is_none());
    fs2::FileExt::try_lock_exclusive(&same).unwrap();
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn ungranted_agent_or_missing_shell_omits_the_section() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    write_manifest(home.path(), &["tool_a"], &["evt.x"], "complete");
    let foreign = canonical_config(&["other-agent"]);
    assert!(render(home.path(), agent_home.path(), "agent-a", &foreign, true).is_none());
    let own = canonical_config(&["agent-a"]);
    assert!(render(home.path(), agent_home.path(), "agent-a", &own, false).is_none());
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn unmaterialized_installation_hints_discovery_without_schema_paths() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let config = canonical_config(&["agent-a"]);
    let first = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(!first.contains("## Bound Connectors"));
    assert!(first.contains("Connector access enabled. Run `holon connector tools`"));
    assert!(!first.contains("Event catalog not yet synced"));
    assert!(!first.contains("holon config connector sync"));
    assert!(!first.contains("tools/"));
    assert!(!first.contains("events/"));
    let second = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert_eq!(first, second);
}

#[test]
fn connector_access_exposes_all_declared_tools_and_events_and_clarifies_subscriptions() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    write_manifest(
        home.path(),
        &["tool_a", "tool_b", "tool_c"],
        &["evt.x", "evt.y"],
        "complete",
    );
    // Even a legacy narrowed binding projects to connector-wide access.
    let config = legacy_config(vec![legacy_grant("agent-a", &["tool_b"], &["evt.y"])]);
    let first = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(!first.contains("## Bound Connectors"));
    assert!(
        first.starts_with("Connector access lets you use a connector's declared tools and events")
    );
    let rendered_section = holon_context::render_section(
        &holon_context::system_prompt::connector_usage_contract_section(first.clone()),
    );
    assert!(rendered_section.starts_with(
        "## connector_usage_contract\nConnector access lets you use a connector's declared tools and events"
    ));
    assert!(!rendered_section.contains("## Bound Connectors"));
    assert!(first.contains("does not automatically deliver events"));
    assert!(first.contains("holon inbox follow-pr"));
    assert!(first.contains("holon connector call <connector_id> <tool_name> --args-stdin"));
    assert!(first.contains("--timeout <DURATION>"));
    assert!(first.contains("request_timeout_ms"));
    assert!(first.contains("connector_call_result_unknown"));
    assert!(first.contains("do not retry automatically"));
    assert!(first.contains("`tool_a`"));
    assert!(first.contains("`tool_b`"));
    assert!(first.contains("`tool_c`"));
    assert!(first.contains("`evt.x`"));
    assert!(first.contains("`evt.y`"));
    let second = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert_eq!(first, second);
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn large_tool_catalog_references_global_index_and_cleans_stale_scoped_indexes() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a", "evt.b"], "complete");

    // Seed a legacy per-agent scoped index to ensure render cleans it up.
    let stale_scoped = agent_home.path().join(".holon/connectors/catalog/index.md");
    fs::create_dir_all(stale_scoped.parent().unwrap()).unwrap();
    fs::write(&stale_scoped, "stale").unwrap();

    let config = canonical_config(&["agent-a"]);
    let prompt = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(prompt.contains("12 exposed tools"));
    assert!(prompt.contains(
        home.path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
    assert!(!stale_scoped.exists());
}

#[test]
fn not_enumerated_events_hint_sync_without_fake_schema_paths() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a"], "not_enumerated");
    let config = canonical_config(&["agent-a"]);
    let prompt = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(prompt.contains(
        "Event catalog not yet synced. Ask the operator to run `holon config connector sync` for event schemas."
    ));
    assert!(!prompt.contains("events/"));
    assert!(prompt.contains(
        home.path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
}
