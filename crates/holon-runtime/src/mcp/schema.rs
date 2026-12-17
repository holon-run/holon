//! Local public MCP catalogs. Connection options are never part of a snapshot.

use super::{
    credentials::{build_connect_options, connect_mcp_client},
    http_catalog, McpHostError, McpToolSummary,
};
use anyhow::{ensure, Context, Result};
use holon_config::{load_persisted_config_at, persisted_config_path, ConnectorInstanceConfigFile};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};
use uxc_mcp::{ListEventsParams, McpClient, McpDiscovery, McpTool};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventsState {
    Complete,
    NotEnumerated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ServerInfo {
    name: String,
    version: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub(crate) connector_id: String,
    transport: String,
    server_info: Option<ServerInfo>,
    pub(crate) tools: Vec<Entry>,
    pub(crate) events: Vec<Entry>,
    pub(crate) events_state: EventsState,
    tools_digest: String,
}

impl Manifest {
    pub(crate) fn server_name(&self) -> Option<&str> {
        self.server_info.as_ref().map(|server| server.name.as_str())
    }

    pub(crate) fn visible_events(&self) -> &[Entry] {
        match self.events_state {
            EventsState::Complete => &self.events,
            EventsState::NotEnumerated => &[],
        }
    }
}

pub(super) fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn safe_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.bytes().all(safe_byte)
}

// Keep ordinary installation IDs unchanged. Legacy IDs can contain arbitrary
// non-whitespace characters, so reserve an internal namespace for their paths.
pub(crate) fn installation_component(id: &str) -> String {
    if safe_name(id) && id == id.to_ascii_lowercase() {
        id.into()
    } else {
        format!(".id-{}", digest(id))
    }
}

pub(super) const CATALOG_ROOT: &str = "connectors";

pub(crate) fn catalog_dir(home: &Path, id: &str) -> PathBuf {
    home.join(CATALOG_ROOT).join(installation_component(id))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct CachedCatalogItemSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct CachedCatalogSummary {
    pub synced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    pub tools: Vec<CachedCatalogItemSummary>,
    pub events: Vec<CachedCatalogItemSummary>,
    pub events_enumerated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CachedCatalogCounts {
    pub tool_count: usize,
    pub event_count: usize,
}

pub fn read_cached_catalog_counts(home: &Path, id: &str) -> Option<CachedCatalogCounts> {
    let manifest = read_manifest(home, id).ok()??;
    Some(CachedCatalogCounts {
        tool_count: manifest.tools.len(),
        event_count: manifest.visible_events().len(),
    })
}

fn read_cached_item_description(dir: &Path, subdir: &str, file: &str) -> Option<String> {
    let bytes = fs::read(dir.join(subdir).join(file)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn read_cached_catalog_summary(home: &Path, id: &str) -> Result<Option<CachedCatalogSummary>> {
    let Some(manifest) = read_manifest(home, id)? else {
        return Ok(None);
    };
    let dir = catalog_dir(home, id);
    let synced_at = fs::metadata(dir.join("manifest.json"))
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(|modified| chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339());
    let tools = manifest
        .tools
        .iter()
        .map(|entry| CachedCatalogItemSummary {
            name: entry.name.clone(),
            description: read_cached_item_description(&dir, "tools", &entry.file),
        })
        .collect();
    let events = manifest
        .visible_events()
        .iter()
        .map(|entry| CachedCatalogItemSummary {
            name: entry.name.clone(),
            description: read_cached_item_description(&dir, "events", &entry.file),
        })
        .collect();
    let (server_name, server_version) = match manifest.server_info {
        Some(info) => (Some(info.name), Some(info.version)),
        None => (None, None),
    };
    Ok(Some(CachedCatalogSummary {
        synced: true,
        synced_at,
        server_name,
        server_version,
        tools,
        events,
        events_enumerated: manifest.events_state == EventsState::Complete,
    }))
}

pub(crate) fn read_manifest(home: &Path, id: &str) -> Result<Option<Manifest>> {
    let bytes = match fs::read(catalog_dir(home, id).join("manifest.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(manifest.connector_id == id, "MCP manifest ID mismatch");
    ensure!(
        manifest
            .tools
            .iter()
            .chain(&manifest.events)
            .all(|entry| entry.file.strip_suffix(".json").is_some_and(safe_name)),
        "MCP manifest has an invalid schema file name"
    );
    Ok(Some(manifest))
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    fs::write(path, bytes)?;
    Ok(())
}

fn write_entries(dir: &Path, entries: BTreeMap<String, Value>) -> Result<Vec<Entry>> {
    fs::create_dir(dir)?;
    let mut counts = BTreeMap::new();
    for name in entries.keys() {
        *counts.entry(name.to_ascii_lowercase()).or_insert(0_u32) += 1;
    }
    let mut used: BTreeSet<_> = entries
        .keys()
        .filter(|name| safe_name(name) && counts[&name.to_ascii_lowercase()] == 1)
        .map(|name| format!("{}.json", name.to_ascii_lowercase()))
        .collect();
    let mut result = Vec::new();
    for (name, value) in entries {
        let file = if safe_name(&name) && counts[&name.to_ascii_lowercase()] == 1 {
            format!("{name}.json")
        } else {
            let slug: String = name
                .bytes()
                .take(100)
                .map(|byte| if safe_byte(byte) { byte as char } else { '-' })
                .collect();
            let slug = slug.trim_matches(['.', '-']);
            let slug = if slug.is_empty() { "schema" } else { slug };
            let hash = digest(&name);
            let mut candidate = format!("{slug}-{}.json", &hash[..8]);
            let mut n = 0;
            while !used.insert(candidate.to_ascii_lowercase()) {
                n += 1;
                candidate = format!("{slug}-{n}-{}.json", &hash[..8]);
            }
            candidate
        };
        write_json(&dir.join(&file), &value)?;
        result.push(Entry { name, file });
    }
    Ok(result)
}

pub(crate) fn path_code(value: &Path) -> String {
    code(&value.to_string_lossy())
}

pub(crate) fn code(value: &str) -> String {
    let text: String = value
        .chars()
        .flat_map(|ch| {
            if ch.is_control() {
                ch.escape_default().collect::<Vec<_>>()
            } else {
                vec![ch]
            }
        })
        .collect();
    let width = text.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1;
    let fence = "`".repeat(width);
    if width > 1 {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

pub(crate) fn render_index<'a>(
    id: &str,
    description: Option<&str>,
    global_dir: &Path,
    tools: impl IntoIterator<Item = &'a Entry>,
    events: impl IntoIterator<Item = &'a Entry>,
) -> String {
    use std::fmt::Write as _;
    let mut index = format!("# MCP {}\n", code(id));
    if let Some(description) = description {
        let _ = writeln!(index, "\n{}", code(description));
    }
    index.push_str("\nRead the schema before calling `holon connector call <connector_id> <tool_name> --args-stdin`.\n");
    for (kind, entries) in [
        ("tools", tools.into_iter().collect::<Vec<_>>()),
        ("events", events.into_iter().collect()),
    ] {
        if entries.is_empty() {
            continue;
        }
        let _ = writeln!(index, "\n## {kind}");
        for entry in entries {
            let _ = writeln!(
                index,
                "- {} → {}",
                code(&entry.name),
                path_code(&global_dir.join(kind).join(&entry.file)),
            );
        }
    }
    index
}

fn cache_lock(home: &Path) -> Result<File> {
    let root = home.join(CATALOG_ROOT);
    fs::create_dir_all(&root)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".write.lock"))?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn swap_dirs(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // Both names are owned NUL-terminated paths and remain alive for the call.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn swap_dirs(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        ErrorKind::Unsupported,
        "atomic MCP directory replacement is unavailable",
    ))
}

pub fn remove_installation_cache(home: &Path, id: &str) -> Result<()> {
    let _lock = cache_lock(home)?;
    let legacy = home.join("mcp").join(installation_component(id));
    for dir in [catalog_dir(home, id), legacy] {
        match fs::remove_dir_all(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    super::temp_dir::remove(home, id)
}

fn tool_definitions(tools: &[McpTool]) -> Result<BTreeMap<String, Value>> {
    tools
        .iter()
        .map(|tool| {
            let schema = McpToolSummary {
                name: tool.name.clone(),
                title: tool.title.clone(),
                description: tool.description.clone(),
                input_schema: tool.input_schema.clone(),
                output_schema: tool.output_schema.clone(),
            };
            summary_definition(&schema)
        })
        .collect()
}

fn summary_definition(tool: &McpToolSummary) -> Result<(String, Value)> {
    Ok((tool.name.clone(), serde_json::to_value(tool)?))
}

fn mcp_server_info(discovery: &McpDiscovery) -> Option<ServerInfo> {
    discovery.server_info.as_ref().map(|info| ServerInfo {
        name: info.name.clone(),
        version: info.version.clone(),
    })
}

pub(super) fn tools_need_refresh(home: &Path, id: &str, tools: &[McpTool]) -> Result<bool> {
    let Some(manifest) = read_manifest(home, id)? else {
        return Ok(true);
    };
    Ok(manifest.tools_digest != digest(serde_json::to_vec(&tool_definitions(tools)?)?))
}

pub(super) fn write_tools(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    discovery: &McpDiscovery,
    tools: &[McpTool],
) -> Result<()> {
    write_catalog(
        home,
        id,
        installation,
        mcp_server_info(discovery),
        tool_definitions(tools)?,
        None,
    )
}

fn write_catalog(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    server_info: Option<ServerInfo>,
    tools: BTreeMap<String, Value>,
    events: Option<BTreeMap<String, Value>>,
) -> Result<()> {
    let _lock = cache_lock(home)?;
    let config = persisted_config_path(home);
    if config.try_exists()? {
        ensure!(
            load_persisted_config_at(&config)?
                .connectors
                .instances
                .get(id)
                == Some(installation),
            "connector installation changed during schema discovery"
        );
    }
    let dir = catalog_dir(home, id);
    let old = read_manifest(home, id).ok().flatten();
    let tools_digest = digest(serde_json::to_vec(&tools)?);
    let transport = installation.transport.kind_str();
    let same_server = old
        .as_ref()
        .is_some_and(|old| old.server_info == server_info && old.transport == transport);
    if events.is_none()
        && same_server
        && old
            .as_ref()
            .is_some_and(|old| old.tools_digest == tools_digest)
    {
        return Ok(());
    }
    let stage = tempfile::tempdir_in(dir.parent().context("missing MCP cache root")?)?;
    let tools = write_entries(&stage.path().join("tools"), tools)?;
    let (events, events_state) = if let Some(events) = events {
        (
            write_entries(&stage.path().join("events"), events)?,
            EventsState::Complete,
        )
    } else if let Some(old) = old {
        if !old.events.is_empty() {
            fs::create_dir(stage.path().join("events"))?;
        }
        for entry in &old.events {
            fs::copy(
                dir.join("events").join(&entry.file),
                stage.path().join("events").join(&entry.file),
            )?;
        }
        (
            old.events,
            if same_server {
                old.events_state
            } else {
                EventsState::NotEnumerated
            },
        )
    } else {
        (Vec::new(), EventsState::NotEnumerated)
    };
    let manifest = Manifest {
        connector_id: id.into(),
        transport: transport.into(),
        server_info,
        tools,
        events,
        events_state,
        tools_digest,
    };
    write_json(&stage.path().join("manifest.json"), &manifest)?;
    fs::write(
        stage.path().join("index.md"),
        render_index(
            id,
            installation
                .description
                .as_deref()
                .or(manifest.server_name()),
            &dir,
            &manifest.tools,
            manifest.visible_events(),
        ),
    )?;
    if dir.symlink_metadata().is_ok() {
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "MCP cache path is not a real directory"
        );
        swap_dirs(stage.path(), &dir)?;
    } else {
        fs::rename(stage.path(), &dir)?;
    }
    Ok(())
}

/// Explicit operator discovery; intentionally does not touch the runtime pool.
pub async fn sync_installation(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
) -> Result<BTreeMap<String, String>, McpHostError> {
    if !installation.transport.supports_mcp() {
        let discovery = http_catalog::discover(home, id, installation, Arc::default()).await?;
        write_http_catalog(home, id, installation, discovery.service, &discovery.tools)?;
        return Ok(discovery.skipped_operations);
    }
    let options = build_connect_options(home, id, installation, Arc::default()).await?;
    let mut client = connect_mcp_client(id, options).await?;
    let result = sync_connected(home, id, installation, &mut client).await;
    let _ = client.close().await;
    result.map(|()| BTreeMap::new())
}

pub(super) fn write_http_catalog(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    service: uxc_client::ServiceInfo,
    tools: &[McpToolSummary],
) -> Result<()> {
    let server_info = service.title.map(|name| ServerInfo {
        name,
        version: service.version.unwrap_or_default(),
    });
    write_catalog(
        home,
        id,
        installation,
        server_info,
        tools
            .iter()
            .map(summary_definition)
            .collect::<Result<_>>()?,
        Some(BTreeMap::new()),
    )
}

async fn sync_connected(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    client: &mut McpClient,
) -> Result<(), McpHostError> {
    let discovery = client.discover().await?;
    let tools = client.list_tools().await?;
    let mut events = BTreeMap::new();
    if discovery.capabilities.events {
        events = list_events(client).await?;
    }
    write_catalog(
        home,
        id,
        installation,
        mcp_server_info(&discovery),
        tool_definitions(&tools)?,
        Some(events),
    )?;
    Ok(())
}

async fn list_events(client: &mut McpClient) -> Result<BTreeMap<String, Value>, McpHostError> {
    let mut events = BTreeMap::new();
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    for _ in 0..128 {
        let page = client.list_events_page(ListEventsParams { cursor }).await?;
        for event in page.events {
            let mut definition = json!({ "name": event.name, "delivery": event.delivery });
            for (key, value) in [
                ("title", event.title.map(Value::String)),
                ("description", event.description.map(Value::String)),
                ("input_schema", event.input_schema),
                ("payload_schema", event.payload_schema),
            ] {
                if let Some(value) = value {
                    definition[key] = value;
                }
            }
            events.insert(event.name, definition);
        }
        let Some(next) = page.next_cursor.filter(|cursor| !cursor.is_empty()) else {
            return Ok(events);
        };
        if !seen.insert(next.clone()) {
            return Err(anyhow::anyhow!("MCP events/list returned a repeated cursor").into());
        }
        cursor = Some(next);
    }
    Err(anyhow::anyhow!("MCP events/list exceeded the catalog page limit").into())
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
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
}
