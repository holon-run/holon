use super::schema::{
    self, catalog_dir, code, digest, installation_component, path_code, Entry, EventsState,
    CATALOG_ROOT,
};
use anyhow::{Context, Result};
use holon_config::ConnectorConfigFile;
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::Path,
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
    // Read access config under the same lock as stale-index cleanup.
    let _lock = match scoped_index_lock(home, agent_id) {
        Ok(lock) => lock,
        Err(error) => {
            tracing::warn!(%error, "could not lock scoped MCP indexes");
            return None;
        }
    };
    let config = load_config();
    let root = agent_home.join(".holon").join(CATALOG_ROOT);
    let scoped = BTreeSet::new();
    let mut content = String::new();
    if has_shell {
        for grant in config.list_bound_instances(agent_id) {
            let id = &grant.connector_id;
            let supports_events = config
                .instances
                .get(id)
                .is_some_and(|instance| instance.transport.supports_mcp());
            let manifest = schema::read_manifest(home, id).ok().flatten();
            let description = config
                .instances
                .get(id)
                .and_then(|instance| instance.description.as_deref())
                .or_else(|| {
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
                let tools = manifest.tools.iter().collect::<Vec<_>>();
                let events = if supports_events {
                    manifest.visible_events().iter().collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                if tools.len() > INLINE_TOOL_THRESHOLD {
                    let index = directory.join("index.md");
                    let _ = writeln!(
                        content,
                        "  - {} exposed tools; read {} for tool names and schemas.",
                        tools.len(),
                        path_code(&index)
                    );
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
                    "Available events (subscribe with `holon inbox sub add` or `holon inbox follow-pr`)",
                    &directory.join("events"),
                    &events,
                );
            } else {
                content.push_str("  - Connector access enabled. Run `holon connector tools` with this connector ID to fetch tool schemas.\n");
            }
            if supports_events
                && manifest
                    .as_ref()
                    .is_none_or(|manifest| manifest.events_state == EventsState::NotEnumerated)
            {
                content.push_str("  - Event catalog not yet synced. Ask the operator to run `holon config connector sync` for event schemas.\n");
            }
        }
    }
    remove_unused_indexes(&root, &scoped);
    if content.is_empty() {
        return None;
    }
    Some(format!(
        "## Bound Connectors\n\nConnector access lets you use a connector's declared tools and events, but does not automatically deliver events. Read the tool schema before first use and call tools with `holon connector call <connector_id> <tool_name> --args-stdin` passing a JSON object on stdin (pass `--timeout <DURATION>` only to cap client wait time for one call; otherwise it waits for the connector's `request_timeout_ms`). If a call fails with `connector_call_result_unknown`, the request was already sent and the outcome is unknown—do not retry automatically without checking upstream state. When you need to track a repository or PR, create, inspect, update, or remove your own subscriptions with `holon inbox sub` or `holon inbox follow-pr`. Use `holon inbox read --include-payload` to read and acknowledge your own events, or add `--no-ack` to peek.\n{content}"
    ))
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
