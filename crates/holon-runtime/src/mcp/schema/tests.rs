use super::*;

#[test]
fn manifest_round_trips_written_schema_names_at_the_stem_limit() {
    let home = tempfile::tempdir().unwrap();
    let id = "catalog";
    let dir = catalog_dir(home.path(), id);
    fs::create_dir_all(&dir).unwrap();
    let at_limit = "x".repeat(200);
    let above_limit = "y".repeat(201);
    let tools = write_entries(
        &dir.join("tools"),
        BTreeMap::from([
            (at_limit.clone(), json!({})),
            (above_limit.clone(), json!({})),
        ]),
    )
    .unwrap();
    let events = write_entries(
        &dir.join("events"),
        BTreeMap::from([(at_limit.clone(), json!({}))]),
    )
    .unwrap();
    let manifest = Manifest {
        connector_id: id.into(),
        transport: "stdio".into(),
        server_info: None,
        tools,
        events,
        events_state: EventsState::Complete,
        tools_digest: String::new(),
    };
    write_json(&dir.join("manifest.json"), &manifest).unwrap();

    let read = read_manifest(home.path(), id).unwrap().unwrap();
    let expected = format!("{at_limit}.json");
    assert_eq!(read.tools[0].file, expected);
    assert_eq!(read.events[0].file, expected);
    assert_eq!(read.tools[1].name, above_limit);
    assert_ne!(read.tools[1].file, format!("{above_limit}.json"));
    assert!(dir.join("tools").join(&read.tools[1].file).is_file());
}

#[test]
fn render_index_mentions_timeout_and_result_unknown_no_auto_retry() {
    let dir = Path::new("/tmp/connectors/demo");
    let tool = Entry {
        name: "send_document".into(),
        file: "send_document.json".into(),
    };
    let index = render_index("demo", Some("Demo"), dir, [&tool], []);
    assert!(index.contains("holon connector call <connector_id> <tool_name> --args-stdin"));
    assert!(index.contains("--timeout <DURATION>"));
    assert!(index.contains("connector_call_result_unknown"));
}

#[test]
fn write_tools_marks_tool_only_server_events_complete_and_keeps_event_capable_not_enumerated() {
    use holon_config::{
        ConnectorAccessConfigFile, ConnectorConfigFile, ConnectorTransportConfigFile,
    };

    let home = tempfile::tempdir().unwrap();
    let agent_home = tempfile::tempdir().unwrap();
    let installation = ConnectorInstanceConfigFile {
        enabled: true,
        description: Some("Demo MCP".into()),
        transport: ConnectorTransportConfigFile::Stdio {
            program: "demo-mcp".into(),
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
    };
    let tools = BTreeMap::from([(
        "ping".into(),
        json!({
            "name": "ping",
            "description": "Ping tool",
            "input_schema": { "type": "object" }
        }),
    )]);

    // Tool-only MCP server (capabilities.events == false) records EventsState::Complete
    // and does not prompt the operator for `holon config connector sync`.
    write_discovered_tools(
        home.path(),
        "tool-only",
        &installation,
        Some(ServerInfo {
            name: "tool-only".into(),
            version: "1.0.0".into(),
        }),
        false,
        tools.clone(),
    )
    .unwrap();
    let tool_only_manifest = read_manifest(home.path(), "tool-only").unwrap().unwrap();
    assert_eq!(tool_only_manifest.events_state, EventsState::Complete);
    assert!(tool_only_manifest.events.is_empty());

    // Event-capable MCP server (capabilities.events == true) remains NotEnumerated until sync.
    write_discovered_tools(
        home.path(),
        "event-capable",
        &installation,
        Some(ServerInfo {
            name: "event-capable".into(),
            version: "1.0.0".into(),
        }),
        true,
        tools,
    )
    .unwrap();
    let event_capable_manifest = read_manifest(home.path(), "event-capable")
        .unwrap()
        .unwrap();
    assert_eq!(
        event_capable_manifest.events_state,
        EventsState::NotEnumerated
    );

    let config_for = |id: &str| ConnectorConfigFile {
        instances: BTreeMap::from([(id.into(), installation.clone())]),
        access: Some(vec![ConnectorAccessConfigFile {
            agent_id: "agent-a".into(),
            connector_id: id.into(),
        }]),
        bindings: Vec::new(),
    };
    let tool_only_prompt =
        super::super::prompt::render(home.path(), agent_home.path(), "agent-a", true, || {
            config_for("tool-only")
        })
        .unwrap();
    assert!(!tool_only_prompt.contains("Event catalog not yet synced"));
    assert!(!tool_only_prompt.contains("holon config connector sync"));

    let event_capable_prompt =
        super::super::prompt::render(home.path(), agent_home.path(), "agent-a", true, || {
            config_for("event-capable")
        })
        .unwrap();
    assert!(event_capable_prompt.contains(
        "Event catalog not yet synced. Ask the operator to run `holon config connector sync` for event schemas."
    ));
}
