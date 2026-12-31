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
