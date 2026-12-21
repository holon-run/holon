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
mod tests;
