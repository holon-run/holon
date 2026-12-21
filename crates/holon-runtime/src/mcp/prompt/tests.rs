use super::*;
use holon_config::{
    ConnectorBindingConfigFile, ConnectorInstanceConfigFile, ConnectorTransportConfigFile,
    McpEventBindingConfigFile,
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

fn grant(agent: &str, tools: &[&str], events: &[&str]) -> ConnectorBindingConfigFile {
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

fn config(bindings: Vec<ConnectorBindingConfigFile>) -> ConnectorConfigFile {
    ConnectorConfigFile {
        instances: BTreeMap::from([(ID.into(), installation())]),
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
    let foreign = config(vec![grant("other-agent", &["tool_a"], &[])]);
    assert!(render(home.path(), agent_home.path(), "agent-a", &foreign, true).is_none());
    let own = config(vec![grant("agent-a", &["tool_a"], &[])]);
    assert!(render(home.path(), agent_home.path(), "agent-a", &own, false).is_none());
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn unmaterialized_installation_lists_granted_names_without_schema_paths() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let config = config(vec![grant("agent-a", &["tool_a"], &["evt.x"])]);
    let first = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(first.contains("Configured tool exposure: `tool_a`. Run `holon connector tools`"));
    assert!(first.contains(
        "Configured event bindings: `evt.x`. Ask the operator to run `holon config connector sync`"
    ));
    assert!(!first.contains("tools/"));
    assert!(!first.contains("events/"));
    let second = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert_eq!(first, second);
}

#[test]
fn inline_grants_list_only_authorized_entries_and_are_byte_stable() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    write_manifest(
        home.path(),
        &["tool_a", "tool_b", "tool_c"],
        &["evt.x", "evt.y"],
        "complete",
    );
    let config = config(vec![grant("agent-a", &["tool_b"], &["evt.y"])]);
    let first = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(first.starts_with("## Bound Connectors\n"));
    assert!(first.contains("holon connector call <connector_id> <tool_name> --args-stdin"));
    assert!(first.contains("Exposed tools: `tool_b`"));
    assert!(first.contains(
        home.path()
            .join("connectors/catalog/tools/tool_b.json")
            .to_string_lossy()
            .as_ref()
    ));
    assert!(!first.contains("tool_a"));
    assert!(!first.contains("tool_c"));
    assert!(first.contains("Bound events (`holon inbox sub add`): `evt.y`"));
    assert!(first.contains(
        home.path()
            .join("connectors/catalog/events/evt-y.json")
            .to_string_lossy()
            .as_ref()
    ));
    assert!(!first.contains("evt.x"));
    let second = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert_eq!(first, second);
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn wildcard_with_partial_events_grants_prunes_the_scoped_index() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a", "evt.b"], "complete");
    let config = config(vec![grant("agent-a", &["*"], &["evt.a"])]);
    let scoped = agent_home.path().join(".holon/connectors/catalog/index.md");
    let first = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(first.contains("12 exposed tools"));
    assert!(first.contains(scoped.to_string_lossy().as_ref()));
    let index = fs::read_to_string(&scoped).unwrap();
    for tool in &tools {
        assert!(index.contains(&format!("- `{tool}`")));
        assert!(index.contains(
            home.path()
                .join(format!("connectors/catalog/tools/{tool}.json"))
                .to_string_lossy()
                .as_ref()
        ));
    }
    assert!(index.contains("`evt.a`"));
    assert!(!index.contains("evt.b"));
    assert!(!first.contains("evt.b"));
    assert!(!first.contains(
        home.path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
    let second = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert_eq!(first, second);
}

#[test]
fn wildcard_with_all_events_or_no_events_references_the_global_index() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a", "evt.b"], "complete");
    let all = config(vec![grant("agent-a", &["*"], &["evt.a", "evt.b"])]);
    let prompt = render(home.path(), agent_home.path(), "agent-a", &all, true).unwrap();
    assert!(prompt.contains("12 exposed tools"));
    assert!(prompt.contains(
        home.path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
    assert!(!agent_home.path().join(".holon").exists());

    let empty_home = tempfile::tempdir().unwrap();
    write_manifest(empty_home.path(), &names, &[], "complete");
    let wildcard = config(vec![grant("agent-a", &["*"], &[])]);
    let prompt = render(
        empty_home.path(),
        agent_home.path(),
        "agent-a",
        &wildcard,
        true,
    )
    .unwrap();
    assert!(prompt.contains(
        empty_home
            .path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
}

#[test]
fn not_enumerated_events_hint_sync_without_fake_schema_paths() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a"], "not_enumerated");
    let config = config(vec![grant("agent-a", &["*"], &["evt.a"])]);
    let prompt = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(prompt
            .contains("Configured event bindings: `evt.a`. Ask the operator to run `holon config connector sync` for event schemas."));
    assert!(!prompt.contains("events/"));
    // No visible events, so the wildcard grant may point at the global index,
    // which itself omits unenumerated events.
    assert!(prompt.contains(
        home.path()
            .join("connectors/catalog/index.md")
            .to_string_lossy()
            .as_ref()
    ));
    assert!(!agent_home.path().join(".holon").exists());
}

#[test]
fn explicit_tool_subset_over_threshold_prunes_to_granted_tools() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a"], "complete");
    let granted: Vec<&str> = names.iter().take(11).copied().collect();
    let config = config(vec![grant("agent-a", &granted, &["evt.a"])]);
    let scoped = agent_home.path().join(".holon/connectors/catalog/index.md");
    let prompt = render(home.path(), agent_home.path(), "agent-a", &config, true).unwrap();
    assert!(prompt.contains("11 exposed tools"));
    assert!(prompt.contains(scoped.to_string_lossy().as_ref()));
    let index = fs::read_to_string(&scoped).unwrap();
    assert!(index.contains("`tool_11`"));
    assert!(!index.contains("tool_12"));
    assert!(index.contains("`evt.a`"));
}

#[test]
fn shrinking_grants_removes_the_stale_scoped_index() {
    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let tools = twelve_tools();
    let names: Vec<&str> = tools.iter().map(String::as_str).collect();
    write_manifest(home.path(), &names, &["evt.a", "evt.b"], "complete");
    let partial = config(vec![grant("agent-a", &["*"], &["evt.a"])]);
    let scoped = agent_home.path().join(".holon/connectors/catalog/index.md");
    render(home.path(), agent_home.path(), "agent-a", &partial, true).unwrap();
    assert!(scoped.is_file());
    let complete = config(vec![grant("agent-a", &["*"], &["evt.a", "evt.b"])]);
    render(home.path(), agent_home.path(), "agent-a", &complete, true).unwrap();
    assert!(!scoped.exists());
    let revoked = config(vec![]);
    assert!(render(home.path(), agent_home.path(), "agent-a", &revoked, true).is_none());
    assert!(!scoped.exists());
}
