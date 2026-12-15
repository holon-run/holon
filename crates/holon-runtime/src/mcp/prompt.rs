use super::schema::{
    self, catalog_dir, code, digest, installation_component, path_code, Entry, EventsState,
    CATALOG_ROOT,
};
use anyhow::{ensure, Context, Result};
use holon_config::ConnectorConfigFile;
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
};

const INLINE_TOOL_THRESHOLD: usize = 10;

pub(super) fn render(
    home: &Path,
    agent_home: &Path,
    agent_id: &str,
    has_shell: bool,
    load_config: impl FnOnce() -> ConnectorConfigFile,
) -> Option<String> {
    // Both the daemon and the offline prompt preview can update this cache.
    // Read bindings under the same lock as publication and stale-index cleanup.
    let _lock = match scoped_index_lock(home, agent_id) {
        Ok(lock) => lock,
        Err(error) => {
            tracing::warn!(%error, "could not lock scoped MCP indexes");
            return None;
        }
    };
    let config = load_config();
    let root = agent_home.join(".holon").join(CATALOG_ROOT);
    let mut scoped = BTreeSet::new();
    let mut content = String::new();
    if has_shell {
        for mut grant in config.list_bound_instances(agent_id) {
            if grant.granted_tools.is_empty() && grant.granted_events.is_empty() {
                continue;
            }
            grant.granted_tools.sort();
            grant.granted_events.sort();
            let id = &grant.connector_id;
            let manifest = schema::read_manifest(home, id).ok().flatten();
            let description = config.instances[id].description.as_deref().or_else(|| {
                manifest
                    .as_ref()
                    .and_then(|manifest| manifest.server_name())
            });
            let _ = write!(content, "\n- **{}**", code(id));
            if let Some(description) = description {
                let _ = write!(content, " — {}", code(description));
            }
            content.push('\n');

            let directory = catalog_dir(home, id);
            if let Some(manifest) = &manifest {
                let wildcard = grant.granted_tools.iter().any(|name| name == "*");
                let tools = manifest
                    .tools
                    .iter()
                    .filter(|entry| {
                        wildcard || grant.granted_tools.binary_search(&entry.name).is_ok()
                    })
                    .collect::<Vec<_>>();
                let events = manifest
                    .visible_events()
                    .iter()
                    .filter(|entry| grant.granted_events.binary_search(&entry.name).is_ok())
                    .collect::<Vec<_>>();
                if tools.len() > INLINE_TOOL_THRESHOLD {
                    let index = if wildcard && events.len() == manifest.visible_events().len() {
                        Some(directory.join("index.md"))
                    } else {
                        let component = installation_component(id);
                        let index = schema::render_index(
                            id,
                            description,
                            &directory,
                            tools.iter().copied(),
                            events.iter().copied(),
                        );
                        match write_scoped_index(&root, &component, &index) {
                            Ok(index) => {
                                scoped.insert(component);
                                Some(index)
                            }
                            Err(error) => {
                                tracing::warn!(id, %error, "could not publish scoped MCP index");
                                None
                            }
                        }
                    };
                    let _ = write!(content, "  - {} exposed tools", tools.len());
                    match index {
                        Some(index) => {
                            let _ = writeln!(
                                content,
                                "; read {} for tool names and schemas.",
                                path_code(&index)
                            );
                        }
                        None => content.push_str(
                            "; use `holon connector tools` with this connector ID to inspect them.\n",
                        ),
                    }
                } else {
                    append_entries(
                        &mut content,
                        "Exposed tools",
                        &directory.join("tools"),
                        &tools,
                    );
                }
                append_entries(
                    &mut content,
                    "Bound events (`holon inbox sub add`)",
                    &directory.join("events"),
                    &events,
                );
            } else if !grant.granted_tools.is_empty() {
                let tools = names(&grant.granted_tools);
                let _ = writeln!(content, "  - Configured tool exposure: {tools}. Run `holon connector tools` with this connector ID to fetch tool schemas.");
            }
            if !grant.granted_events.is_empty()
                && manifest
                    .as_ref()
                    .is_none_or(|manifest| manifest.events_state == EventsState::NotEnumerated)
            {
                let events = names(&grant.granted_events);
                let _ = writeln!(content, "  - Configured event bindings: {events}. Ask the operator to run `holon config connector sync` for event schemas.");
            }
        }
    }
    remove_unused_indexes(&root, &scoped);
    if content.is_empty() {
        return None;
    }
    Some(format!(
        "## Bound Connectors\n\nOnly exposed tools are listed. Read the tool schema before first use. Call with `holon connector call <connector_id> <tool_name> --args-stdin` and pass a JSON object on stdin.\n{content}"
    ))
}

fn names(values: &[String]) -> String {
    values
        .iter()
        .map(|name| code(name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_entries(content: &mut String, label: &str, dir: &Path, entries: &[&Entry]) {
    if !entries.is_empty() {
        let _ = write!(content, "  - {label}: ");
        for (i, entry) in entries.iter().enumerate() {
            if i > 0 {
                content.push_str(", ");
            }
            let _ = write!(
                content,
                "{} ({})",
                code(&entry.name),
                path_code(&dir.join(&entry.file))
            );
        }
        content.push('\n');
    }
}

fn real_dir(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

/// Invalidate one connector's cached index after a persisted unbind. Prompts
/// rebuild any still-needed index on their next render.
pub fn invalidate_scoped_indexes(home: &Path, agent: &str, connector_id: &str) -> Result<()> {
    let agents = home.join("agents");
    if !real_dir(&agents) {
        return Ok(());
    }
    let component = installation_component(connector_id);
    let invalidate = |id: &str| -> Result<()> {
        let agent_home = agents.join(id);
        let holon = agent_home.join(".holon");
        let root = holon.join(CATALOG_ROOT);
        let dir = root.join(&component);
        // Take the lock even before an index exists: a render started before
        // the committed edit might still be publishing the old catalog.
        let _lock = scoped_index_lock(home, id)?;
        if [&agent_home, &holon, &root, &dir]
            .into_iter()
            .all(|p| real_dir(p))
        {
            match fs::remove_file(dir.join("index.md")) {
                Ok(()) => (),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    };
    if agent != "*" {
        crate::types::ids::validate_agent_id_format(agent)?;
        return invalidate(agent);
    }
    for item in fs::read_dir(&agents)? {
        let item = item?;
        if let Some(id) = item.file_name().to_str() {
            if crate::types::ids::validate_agent_id_format(id).is_ok() {
                if let Err(error) = invalidate(id) {
                    tracing::warn!(%error, "could not invalidate scoped connector index");
                }
            }
        }
    }
    Ok(())
}

fn scoped_index_lock_file(home: &Path, agent_id: &str) -> Result<File> {
    // Keep the lock in runtime-owned storage, outside the agent's cache.
    let dir = home.join(CATALOG_ROOT).join(".prompt-locks");
    fs::create_dir_all(&dir)?;
    let path = dir.join(digest(agent_id));
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .context("open scoped MCP index lock")
}

fn scoped_index_lock(home: &Path, agent_id: &str) -> Result<File> {
    let lock = scoped_index_lock_file(home, agent_id)?;
    fs2::FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}

fn write_scoped_index(root: &Path, component: &str, content: &str) -> Result<PathBuf> {
    let holon = root.parent().expect("scoped MCP root has a parent");
    let directory = root.join(component);
    for path in [holon, root, &directory] {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        ensure!(
            real_dir(path),
            "scoped MCP index parent is not a real directory"
        );
    }
    let index = directory.join("index.md");
    if index
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
        && fs::read(&index).is_ok_and(|old| old == content.as_bytes())
    {
        return Ok(index);
    }
    let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
    staged.write_all(content.as_bytes())?;
    staged.persist(&index)?;
    Ok(index)
}

fn remove_unused_indexes(root: &Path, scoped: &BTreeSet<String>) {
    if !root.parent().is_some_and(real_dir) || !real_dir(root) {
        return;
    }
    let Ok(items) = fs::read_dir(root) else {
        return;
    };
    for item in items.flatten() {
        if scoped.contains(item.file_name().to_string_lossy().as_ref())
            || !item.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        if let Err(error) = fs::remove_file(item.path().join("index.md")) {
            if error.kind() != ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove stale scoped MCP index");
            }
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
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
                .map(|name| {
                    json!({ "name": name, "file": format!("{}.json", name.replace('.', "-")) })
                })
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
}
