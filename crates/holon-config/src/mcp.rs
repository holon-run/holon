//! Connector installation registry and per-agent operator grant configuration.
//!
//! Connector instances and bindings live in Holon's configuration
//! (`$HOLON_HOME/config.json`), while secrets live in `$HOLON_HOME/credentials.json`.
//! Agents never supply executable paths, HTTP URLs, or credential profile names.

use super::*;
use anyhow::{bail, Context};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use thiserror::Error;
use url::Url;

mod binding_edit;

pub const DEFAULT_MCP_MIN_POLL_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_MCP_CONNECT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MCP_REQUEST_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MCP_CLOSE_TIMEOUT_MS: u64 = 5_000;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(try_from = "UnvalidatedConnectorConfigFile")]
pub struct ConnectorConfigFile {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub instances: BTreeMap<String, ConnectorInstanceConfigFile>,
    /// Canonical connector-wide access entries (`agent_id` + `connector_id`).
    ///
    /// When absent (`None`), read-time projects legacy `bindings` in memory
    /// with `source = legacy_migrated`. Once present (`Some`), even when empty,
    /// `access` is the sole runtime admission source and legacy `bindings` are
    /// never re-admitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<Vec<ConnectorAccessConfigFile>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<ConnectorBindingConfigFile>,
}

#[derive(Deserialize)]
struct UnvalidatedConnectorConfigFile {
    #[serde(default, alias = "installations")]
    instances: BTreeMap<String, ConnectorInstanceConfigFile>,
    #[serde(default)]
    access: Option<Vec<ConnectorAccessConfigFile>>,
    #[serde(default, alias = "grants")]
    bindings: Vec<ConnectorBindingConfigFile>,
}

impl TryFrom<UnvalidatedConnectorConfigFile> for ConnectorConfigFile {
    type Error = anyhow::Error;

    fn try_from(raw: UnvalidatedConnectorConfigFile) -> Result<Self> {
        let config = Self {
            instances: raw.instances,
            access: raw.access,
            bindings: raw.bindings,
        };
        config.validate()?;
        Ok(config)
    }
}

static WARNED_LEGACY_PROJECTIONS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorNormalizeReport {
    pub materialized: bool,
    pub already_canonical: bool,
    pub access_count: usize,
    pub legacy_binding_count: usize,
    pub warning: Option<String>,
}

impl ConnectorConfigFile {
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty() && self.access.is_none() && self.bindings.is_empty()
    }

    pub fn has_canonical_access(&self) -> bool {
        self.access.is_some()
    }

    pub fn has_legacy_bindings(&self) -> bool {
        !self.bindings.is_empty()
    }

    pub fn is_legacy_migrated(&self) -> bool {
        self.access.is_none() && !self.bindings.is_empty()
    }

    pub fn effective_access_source(&self) -> ConnectorAccessSource {
        if self.access.is_some() {
            ConnectorAccessSource::Canonical
        } else if !self.bindings.is_empty() {
            ConnectorAccessSource::LegacyMigrated
        } else {
            ConnectorAccessSource::Canonical
        }
    }

    /// Return the stable deprecation/migration warning when legacy `bindings`
    /// are being projected into connector-wide access in memory.
    pub fn legacy_migration_warning(&self) -> Option<String> {
        if !self.is_legacy_migrated() {
            return None;
        }
        let projected_count = self.projected_legacy_access().len();
        Some(format!(
            "connectors.bindings ({} legacy row(s)) normalized in memory to connector-wide connectors.access ({} entry/entries, source=legacy_migrated); legacy per-tool/per-event scopes no longer act as runtime admission ceilings. Run `holon config connector normalize` or perform a connector config write to persist canonical connectors.access.",
            self.bindings.len(),
            projected_count
        ))
    }

    /// Project legacy `bindings` into deduplicated connector-wide access entries.
    /// Legacy rows with neither tools nor events are ignored.
    pub fn projected_legacy_access(&self) -> Vec<ConnectorAccessConfigFile> {
        let mut unique = BTreeSet::new();
        for grant in &self.bindings {
            if grant.tools.is_empty() && grant.events.is_empty() {
                continue;
            }
            unique.insert((grant.agent_id.clone(), grant.connector_id.clone()));
        }
        unique
            .into_iter()
            .map(|(agent_id, connector_id)| ConnectorAccessConfigFile {
                agent_id,
                connector_id,
            })
            .collect()
    }

    fn emit_legacy_migration_warning_once(&self, projected: &[ConnectorAccessConfigFile]) {
        if !self.is_legacy_migrated() {
            return;
        }
        let signature = format!(
            "{}:{}",
            self.bindings.len(),
            projected
                .iter()
                .map(|entry| format!("{}=>{}", entry.agent_id, entry.connector_id))
                .collect::<Vec<_>>()
                .join(",")
        );
        let seen = WARNED_LEGACY_PROJECTIONS.get_or_init(|| Mutex::new(BTreeSet::new()));
        let should_warn = if let Ok(mut guard) = seen.lock() {
            if guard.len() >= 1024 {
                !guard.contains(&signature)
            } else {
                guard.insert(signature)
            }
        } else {
            true
        };
        if should_warn {
            if let Some(message) = self.legacy_migration_warning() {
                tracing::warn!(
                    event = "connector_access_legacy_migrated",
                    source = "legacy_migrated",
                    legacy_bindings = self.bindings.len(),
                    normalized_access = projected.len(),
                    "{message}"
                );
            }
        }
    }

    /// Return the effective deduplicated connector-wide access list.
    ///
    /// When `access` is present (`Some`), it is the sole admission source
    /// (even when empty). Only when `access` is absent (`None`) are legacy
    /// `bindings` projected in memory (emitting one stable warning).
    pub fn effective_access(&self) -> Vec<ConnectorAccessConfigFile> {
        if let Some(entries) = &self.access {
            let mut unique = BTreeSet::new();
            for entry in entries {
                unique.insert((entry.agent_id.clone(), entry.connector_id.clone()));
            }
            return unique
                .into_iter()
                .map(|(agent_id, connector_id)| ConnectorAccessConfigFile {
                    agent_id,
                    connector_id,
                })
                .collect();
        }
        if !self.bindings.is_empty() {
            let projected = self.projected_legacy_access();
            self.emit_legacy_migration_warning_once(&projected);
            return projected;
        }
        Vec::new()
    }

    /// Materialize canonical `connectors.access` in place from legacy `bindings`
    /// (when `access` is absent) or canonically deduplicate an existing `access`
    /// list. Legacy `bindings` are preserved untouched on disk for beta rollback
    /// compatibility and migration diagnostics.
    pub fn materialize_access(&mut self) -> ConnectorNormalizeReport {
        if let Some(entries) = &mut self.access {
            let mut unique = BTreeSet::new();
            for entry in entries.iter() {
                unique.insert((entry.agent_id.clone(), entry.connector_id.clone()));
            }
            let deduped: Vec<_> = unique
                .into_iter()
                .map(|(agent_id, connector_id)| ConnectorAccessConfigFile {
                    agent_id,
                    connector_id,
                })
                .collect();
            let changed = deduped != *entries;
            *entries = deduped;
            return ConnectorNormalizeReport {
                materialized: changed,
                already_canonical: true,
                access_count: entries.len(),
                legacy_binding_count: self.bindings.len(),
                warning: None,
            };
        }
        let warning = self.legacy_migration_warning();
        let projected = self.projected_legacy_access();
        let access_count = projected.len();
        self.access = Some(projected);
        ConnectorNormalizeReport {
            materialized: true,
            already_canonical: false,
            access_count,
            legacy_binding_count: self.bindings.len(),
            warning,
        }
    }

    /// Validate the complete registry after editing, including access entries
    /// and legacy bindings that may have been affected by replacing an
    /// installation's transport.
    pub fn validate(&self) -> Result<()> {
        for (connector_id, installation) in &self.instances {
            installation.validate(connector_id)?;
        }
        if let Some(access_entries) = &self.access {
            for entry in access_entries {
                if entry.agent_id.is_empty()
                    || entry
                        .agent_id
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                {
                    bail!("connector access contains invalid agent_id");
                }
                if entry.connector_id.is_empty()
                    || entry.connector_id.len() > 128
                    || matches!(entry.connector_id.as_str(), "." | "..")
                    || entry
                        .connector_id
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                {
                    bail!(
                        "connector access contains invalid connector_id '{}'",
                        entry.connector_id
                    );
                }
            }
        }
        for grant in &self.bindings {
            if !grant.events.is_empty()
                && self
                    .instances
                    .get(&grant.connector_id)
                    .is_some_and(|cfg| !cfg.transport.supports_mcp_events())
            {
                bail!(
                    "connector '{}' does not support event bindings (MCP only)",
                    grant.connector_id
                );
            }
        }
        Ok(())
    }

    /// Return whether `agent_id` has effective connector-wide access to `connector_id`.
    pub fn has_connector_access(&self, agent_id: &str, connector_id: &str) -> bool {
        self.effective_access()
            .iter()
            .any(|entry| entry.connector_id == connector_id && entry.matches_agent(agent_id))
    }

    /// Classify how `agent_id` obtains effective access to `connector_id`.
    pub fn access_scope_for(
        &self,
        agent_id: &str,
        connector_id: &str,
    ) -> Option<ConnectorAccessScope> {
        let effective = self.effective_access();
        let has_direct = effective
            .iter()
            .any(|entry| entry.connector_id == connector_id && entry.agent_id == agent_id);
        let has_inherited = effective
            .iter()
            .any(|entry| entry.connector_id == connector_id && entry.agent_id == "*");
        match (has_direct, has_inherited) {
            (true, true) => Some(ConnectorAccessScope::DirectAndInherited),
            (true, false) => Some(ConnectorAccessScope::Direct),
            (false, true) => Some(ConnectorAccessScope::Inherited),
            (false, false) => None,
        }
    }

    /// Project effective connector-wide access for `connector_id` as wildcard
    /// bindings for package upgrade/rollback diffing (`--allow-operation` and
    /// `--confirm-binding` confirmation gates).
    pub fn effective_switch_bindings(&self, connector_id: &str) -> Vec<ConnectorBindingConfigFile> {
        self.effective_access()
            .into_iter()
            .filter(|entry| entry.connector_id == connector_id)
            .map(|entry| ConnectorBindingConfigFile {
                agent_id: entry.agent_id,
                connector_id: entry.connector_id,
                events: Vec::new(),
                tools: vec!["*".to_owned()],
            })
            .collect()
    }

    /// Resolve an accessible MCP installation for `agent_id` and `event_name`.
    ///
    /// Enforces deterministic connector selection:
    /// - When `installation_id` is explicit, verifies the installation is
    ///   enabled, supports MCP, is launch-permitted, and `agent_id` has
    ///   connector-wide access.
    /// - When `installation_id` is omitted, considers all enabled,
    ///   launch-permitted MCP connectors to which `agent_id` has access:
    ///   0 -> `SourceUnavailable`, 1 -> selected (verified against MCP
    ///   `events/list` by the caller), >1 -> `AmbiguousSource`.
    ///
    /// Delivery modes are decided solely by the MCP server's `EventDescriptor.delivery`;
    /// legacy `allowed_delivery` and `allowed_arguments` are no longer runtime ceilings.
    pub fn resolve_event_binding<'a>(
        &'a self,
        agent_id: &str,
        installation_id: Option<&str>,
        event_name: &str,
        _arguments: &serde_json::Map<String, Value>,
    ) -> std::result::Result<ResolvedMcpEventBinding<'a>, McpBindingError> {
        let event_name = event_name.trim();
        if event_name.is_empty() {
            return Err(McpBindingError::GrantDenied(
                "event_name must not be empty".to_string(),
            ));
        }

        if let Some(explicit_id) = installation_id {
            let explicit_id = explicit_id.trim();
            let Some(installation) = self
                .instances
                .get(explicit_id)
                .filter(|cfg| cfg.enabled && cfg.transport.supports_mcp_events())
            else {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "MCP installation '{explicit_id}' is not configured, disabled, or does not support MCP events"
                )));
            };
            if !installation.transport.launch_permitted() {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "MCP stdio package '{explicit_id}' has not been approved for launch; approve it explicitly before launching"
                )));
            }
            if !self.has_connector_access(agent_id, explicit_id) {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "agent '{agent_id}' does not have access to MCP connector '{explicit_id}'"
                )));
            }
            return Ok(ResolvedMcpEventBinding {
                installation_id: explicit_id.to_string(),
                installation,
                poll: true,
                stream: true,
            });
        }

        let mut candidate_ids = BTreeSet::new();
        for access in self
            .effective_access()
            .into_iter()
            .filter(|entry| entry.matches_agent(agent_id))
        {
            if !self.instances.get(&access.connector_id).is_some_and(|cfg| {
                cfg.enabled
                    && cfg.transport.supports_mcp_events()
                    && cfg.transport.launch_permitted()
            }) {
                continue;
            }
            candidate_ids.insert(access.connector_id);
        }

        match candidate_ids.len() {
            0 => Err(McpBindingError::SourceUnavailable(format!(
                "no accessible MCP installation found for agent '{agent_id}'"
            ))),
            1 => {
                let only_id = candidate_ids.into_iter().next().unwrap();
                self.resolve_event_binding(agent_id, Some(&only_id), event_name, _arguments)
            }
            _ => Err(McpBindingError::AmbiguousSource {
                event_name: event_name.to_string(),
                candidates: candidate_ids.into_iter().collect(),
            }),
        }
    }

    /// Resolve an installation and check whether `agent_id` has connector-wide access.
    pub fn resolve_tool_binding<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
        _tool_name: &str,
    ) -> std::result::Result<&'a ConnectorInstanceConfigFile, McpBindingError> {
        let installation_id = installation_id.trim();
        let Some(installation) = self
            .instances
            .get(installation_id)
            .filter(|cfg| cfg.enabled)
        else {
            return Err(McpBindingError::SourceUnavailable(format!(
                "MCP installation '{installation_id}' is not configured or disabled"
            )));
        };
        if !self.has_connector_access(agent_id, installation_id) {
            return Err(McpBindingError::GrantDenied(format!(
                "agent '{agent_id}' does not have access to connector '{installation_id}'"
            )));
        }
        if !installation.transport.launch_permitted() {
            return Err(McpBindingError::SourceUnavailable(format!(
                "MCP stdio package '{installation_id}' has not been approved for launch; approve it explicitly before launching"
            )));
        }
        Ok(installation)
    }

    /// Return the accessible installation. With connector-wide access, all tools
    /// declared by the connector are visible (`None` filter).
    pub fn resolve_tool_list_binding<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
    ) -> std::result::Result<
        (&'a ConnectorInstanceConfigFile, Option<BTreeSet<String>>),
        McpBindingError,
    > {
        let installation = self.resolve_tool_binding(agent_id, installation_id, "*")?;
        Ok((installation, None))
    }

    /// List enabled, launch-permitted instances to which `agent_id` has
    /// effective connector-wide access.
    pub fn list_bound_instances(&self, agent_id: &str) -> Vec<BoundMcpInstanceSummary> {
        let source = self.effective_access_source();
        let effective = self.effective_access();
        let mut scopes_by_id: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for entry in effective {
            if !entry.matches_agent(agent_id) {
                continue;
            }
            let flags = scopes_by_id
                .entry(entry.connector_id)
                .or_insert((false, false));
            if entry.agent_id == agent_id {
                flags.0 = true;
            }
            if entry.agent_id == "*" {
                flags.1 = true;
            }
        }
        let mut summaries = Vec::new();
        for (connector_id, (has_direct, has_inherited)) in scopes_by_id {
            let Some(installation) = self
                .instances
                .get(&connector_id)
                .filter(|cfg| cfg.enabled && cfg.transport.launch_permitted())
            else {
                continue;
            };
            let supports_events = installation.transport.supports_mcp_events();
            let access_scope = match (has_direct, has_inherited) {
                (true, true) => ConnectorAccessScope::DirectAndInherited,
                (true, false) => ConnectorAccessScope::Direct,
                (false, true) => ConnectorAccessScope::Inherited,
                (false, false) => continue,
            };
            summaries.push(BoundMcpInstanceSummary {
                connector_id,
                transport: installation.transport.kind_str().to_string(),
                has_credential_profile: installation.credential_profile.is_some(),
                granted_events: if supports_events {
                    vec!["*".to_string()]
                } else {
                    Vec::new()
                },
                granted_tools: vec!["*".to_string()],
                source: Some(source),
                access_scope: Some(access_scope),
            });
        }
        summaries
    }

    /// Return the canonical effective event capability tuple for server-host
    /// sharing identity (`effective_auth_digest`).
    pub fn effective_event_grants(
        &self,
        agent_id: &str,
        installation_id: &str,
    ) -> Vec<(String, bool, bool)> {
        if self.has_connector_access(agent_id, installation_id) {
            vec![("*".to_string(), true, true)]
        } else {
            Vec::new()
        }
    }

    /// Returns true when `agent_id` has an explicit per-agent access row on
    /// `installation_id` (rather than inheriting solely from a `"*"` wildcard).
    pub fn has_exact_agent_binding(&self, agent_id: &str, installation_id: &str) -> bool {
        self.effective_access()
            .iter()
            .any(|entry| entry.connector_id == installation_id && entry.agent_id == agent_id)
    }
}

#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum McpSessionScope {
    #[default]
    PerAgent,
    Shared,
}

/// Origin of an installed connector package under
/// `$HOLON_HOME/connector-packages/`. The install path decides the source;
/// a manifest never declares its own origin (stage 2 of #5351).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorPackageSource {
    Official,
    Custom,
}

/// Protocol targeted by an installed connector package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorPackageProtocol {
    Openapi3,
    Mcp,
    Graphql,
    Jsonrpc,
}

impl ConnectorPackageProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openapi3 => "openapi3",
            Self::Mcp => "mcp",
            Self::Graphql => "graphql",
            Self::Jsonrpc => "jsonrpc",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openapi3" => Some(Self::Openapi3),
            "mcp" => Some(Self::Mcp),
            "graphql" => Some(Self::Graphql),
            "jsonrpc" => Some(Self::Jsonrpc),
            _ => None,
        }
    }
}

/// Transport targeted by an installed `protocol: mcp` connector package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorPackageMcpTransport {
    Stdio,
    StreamableHttp,
}

impl ConnectorPackageMcpTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stdio" => Some(Self::Stdio),
            "streamable_http" => Some(Self::StreamableHttp),
            _ => None,
        }
    }
}

impl ConnectorPackageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Custom => "custom",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "official" => Some(Self::Official),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// Validate a connector package id segment (`connectors/<id>/` in the
    /// catalog and the package store).
    pub fn validate_package_id(id: &str) -> Result<()> {
        let valid = !id.is_empty()
            && id.len() <= 128
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !id.starts_with('-')
            && !id.ends_with('-')
            && !id.contains("--");
        if valid {
            Ok(())
        } else {
            bail!("invalid connector package id '{id}'")
        }
    }

    /// Validate a locked three-part package version.
    pub fn validate_package_version(version: &str) -> Result<()> {
        let parts: Vec<&str> = version.split('.').collect();
        let valid = parts.len() == 3
            && parts.iter().all(|part| {
                !part.is_empty() && part.len() <= 9 && part.chars().all(|c| c.is_ascii_digit())
            });
        if valid {
            Ok(())
        } else {
            bail!("invalid connector package version '{version}' (expected MAJOR.MINOR.PATCH)")
        }
    }
}

impl McpSessionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerAgent => "per_agent",
            Self::Shared => "shared",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct ConnectorInstanceConfigFile {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub transport: ConnectorTransportConfigFile,
    /// Optional Holon credential profile ID in `$HOLON_HOME/credentials.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile: Option<String>,
    /// Child environment overrides for `stdio` plugins. Values may reference
    /// `{{secret}}`, `{{username}}`, `{{password}}`, or `{{field}}` from the
    /// bound Holon credential profile. Never exposed to agent shells.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_poll_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_timeout_ms: Option<u64>,
    /// Optional idle TTL in seconds for pooled MCP tool sessions.
    /// `None` or `Some(0)` disables pooling and preserves short-lived
    /// `connect -> call -> close` behavior (default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_ttl_secs: Option<u64>,
    /// Isolation scope for pooled MCP tool sessions (`per_agent` by default, or `shared`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scope: Option<McpSessionScope>,
    /// Legacy poll isolation override retained only for backward-compatible
    /// reading and preservation of explicit `"per_agent"` configurations.
    /// New configurations omit this field; omitted and legacy `"shared"` both
    /// use automatic safe admission for verified replayable streams.
    #[serde(default, skip_serializing_if = "should_skip_poll_scope_serialization")]
    #[schemars(skip)]
    pub poll_scope: Option<McpSessionScope>,
    /// Optional exclusive resource conflict keys forwarded to `uxc_mcp::McpSessionPolicy`.
    /// When another pooled session holds an overlapping key, it is evicted before connecting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive_keys: Vec<String>,
}

impl ConnectorInstanceConfigFile {
    pub fn validate(&self, connector_id: &str) -> Result<()> {
        let trimmed = connector_id.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            || matches!(trimmed, "." | "..")
        {
            return Err(anyhow!("invalid connector ID '{connector_id}'"));
        }
        match &self.transport {
            ConnectorTransportConfigFile::Stdio { program, .. } => {
                if program.trim().is_empty() {
                    return Err(anyhow!(
                        "MCP stdio installation '{connector_id}' requires non-empty program"
                    ));
                }
            }
            ConnectorTransportConfigFile::StreamableHttp { url }
            | ConnectorTransportConfigFile::Graphql { url } => {
                validate_connector_http_url(url, connector_id, "url")?;
            }
            ConnectorTransportConfigFile::Jsonrpc { url, schema_url } => {
                validate_connector_http_url(url, connector_id, "url")?;
                validate_connector_schema_url(schema_url.as_deref(), connector_id)?;
            }
            ConnectorTransportConfigFile::Openapi {
                url,
                schema_url,
                headers,
            } => {
                validate_connector_http_url(url, connector_id, "url")?;
                validate_connector_schema_url(schema_url.as_deref(), connector_id)?;
                for (name, value) in headers {
                    validate_connector_request_header_name(name)?;
                    if http::header::HeaderValue::from_str(value).is_err() {
                        bail!("connector '{connector_id}' contains an invalid static header");
                    }
                }
            }
            ConnectorTransportConfigFile::Package {
                id,
                version,
                protocol,
                mcp_transport,
                config,
                allow_launch,
                ..
            } => {
                ConnectorPackageSource::validate_package_id(id)
                    .with_context(|| format!("connector '{connector_id}'"))?;
                ConnectorPackageSource::validate_package_version(version)
                    .with_context(|| format!("connector '{connector_id}'"))?;
                if mcp_transport.is_some() && *protocol != Some(ConnectorPackageProtocol::Mcp) {
                    bail!(
                        "connector '{connector_id}' cannot declare mcp_transport unless protocol is 'mcp'"
                    );
                }
                if !self.transport.is_mcp_stdio_package() {
                    if !config.is_empty() {
                        bail!("connector '{connector_id}' does not support package config (MCP stdio package only)");
                    }
                    if *allow_launch {
                        bail!("connector '{connector_id}' does not support allow_launch (MCP stdio package only)");
                    }
                }
                for (key, value) in config {
                    let valid_key = !key.is_empty()
                        && key.len() <= 64
                        && key.as_bytes()[0].is_ascii_alphabetic()
                        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
                    if !valid_key {
                        bail!("connector '{connector_id}' contains invalid package config key '{key}'");
                    }
                    if value.chars().any(char::is_control) {
                        bail!("connector '{connector_id}' contains invalid package config value for '{key}'");
                    }
                }
            }
        }
        if !self.transport.is_mcp() && !self.env.is_empty() {
            bail!("connector '{connector_id}' does not support env (manual MCP only)");
        }
        if !self.transport.supports_mcp() {
            for (present, field) in [
                (self.idle_ttl_secs() > 0, "idle_ttl_secs"),
                (!self.exclusive_keys.is_empty(), "exclusive_keys"),
                (self.session_scope.is_some(), "session_scope"),
                (self.poll_scope.is_some(), "poll_scope"),
            ] {
                if present {
                    bail!("connector '{connector_id}' does not support {field} (MCP only)");
                }
            }
        }
        if let Some(profile) = &self.credential_profile {
            normalize_credential_profile_id(profile)?;
        }
        for key in &self.exclusive_keys {
            let trimmed = key.trim();
            if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
                return Err(anyhow!(
                    "connector '{connector_id}' contains invalid exclusive_key"
                ));
            }
        }
        Ok(())
    }

    pub fn min_poll_interval_ms(&self) -> u64 {
        self.min_poll_interval_ms
            .unwrap_or(DEFAULT_MCP_MIN_POLL_INTERVAL_MS)
            .max(100)
    }

    pub fn connect_timeout_ms(&self) -> u64 {
        self.connect_timeout_ms
            .unwrap_or(DEFAULT_MCP_CONNECT_TIMEOUT_MS)
            .max(100)
    }

    pub fn request_timeout_ms(&self) -> u64 {
        self.request_timeout_ms
            .unwrap_or(DEFAULT_MCP_REQUEST_TIMEOUT_MS)
            .max(100)
    }

    pub fn close_timeout_ms(&self) -> u64 {
        self.close_timeout_ms
            .unwrap_or(DEFAULT_MCP_CLOSE_TIMEOUT_MS)
            .max(100)
    }

    pub fn idle_ttl_secs(&self) -> u64 {
        self.idle_ttl_secs.unwrap_or(0)
    }

    pub fn session_scope(&self) -> McpSessionScope {
        self.session_scope.unwrap_or_default()
    }

    /// Returns true only when legacy configuration explicitly pins this
    /// connector to isolated per-agent polling (`"poll_scope": "per_agent"`).
    pub fn forces_isolated_polling(&self) -> bool {
        matches!(self.poll_scope, Some(McpSessionScope::PerAgent))
    }
}

fn should_skip_poll_scope_serialization(scope: &Option<McpSessionScope>) -> bool {
    !matches!(scope, Some(McpSessionScope::PerAgent))
}

/// Validate request header names supplied by a connector config or schema.
/// Transport-owned authentication is not part of this input surface.
pub fn validate_connector_request_header_name(name: &str) -> Result<()> {
    let token = name.strip_prefix(':').unwrap_or(name);
    if http::header::HeaderName::from_bytes(token.as_bytes()).is_err() {
        bail!("invalid connector request header name");
    }
    if name.starts_with(':')
        || [
            "host",
            "content-length",
            "transfer-encoding",
            "connection",
            "upgrade",
            "te",
            "trailer",
            "proxy-authorization",
            "authorization",
        ]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        bail!("connector request header {name:?} is reserved");
    }
    Ok(())
}

fn validate_connector_http_url(raw: &str, connector_id: &str, field: &str) -> Result<()> {
    if Url::parse(raw).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    }) {
        return Ok(());
    }
    bail!("connector '{connector_id}' {field} must be http/https without embedded credentials or fragment")
}

fn validate_connector_schema_url(raw: Option<&str>, connector_id: &str) -> Result<()> {
    let Some(raw) = raw else {
        return Ok(());
    };
    // Validate the operator's locator without opening it.
    if std::path::Path::new(raw).is_absolute() && !raw.chars().any(char::is_control) {
        return Ok(());
    }
    if Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "file"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.to_file_path().is_ok_and(|path| path.is_absolute())
    }) {
        return Ok(());
    }
    validate_connector_http_url(raw, connector_id, "schema_url")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum ConnectorTransportConfigFile {
    Stdio {
        program: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    StreamableHttp {
        url: String,
    },
    Openapi {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema_url: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    Graphql {
        url: String,
    },
    Jsonrpc {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema_url: Option<String>,
    },
    /// Connector driven by an installed catalog package under
    /// `$HOLON_HOME/connector-packages/{official,custom}/<id>/<version>/`.
    /// The runtime resolves it only through the locally locked definition and
    /// never falls back to the catalog origin.
    Package {
        source: ConnectorPackageSource,
        /// Connector package id from the catalog.
        id: String,
        /// Exact locked package version; upgrades and rollbacks switch this
        /// only through an explicit, confirmed configuration transaction.
        version: String,
        /// Protocol of the pinned package (`openapi3`, `mcp`, `graphql`, or
        /// `jsonrpc`). Omitted on legacy stage-2 OpenAPI instances (treated as
        /// `openapi3`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<ConnectorPackageProtocol>,
        /// Transport of a pinned `mcp` package (`stdio` or `streamable_http`).
        /// Omitted on legacy stage-5 MCP stdio instances (treated as `stdio`).
        /// Must stay omitted for non-MCP packages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp_transport: Option<ConnectorPackageMcpTransport>,
        /// Typed configuration values for MCP stdio packages, validated
        /// against the package manifest. Must stay empty for all other packages.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        config: BTreeMap<String, String>,
        /// Explicit operator approval to launch the declared local stdio
        /// command of an MCP stdio package instance. Defaults to false:
        /// browsing, installing, and configuring never launch the command.
        /// Must stay false for all non-stdio packages (including Remote MCP).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_launch: bool,
    },
}

impl ConnectorTransportConfigFile {
    /// Manual MCP transports (`stdio` and `streamable_http`).
    pub fn is_mcp(&self) -> bool {
        matches!(self, Self::Stdio { .. } | Self::StreamableHttp { .. })
    }

    /// True when this transport is a package-backed MCP stdio connector
    /// (requiring explicit `allow_launch` approval before spawning).
    pub fn is_mcp_stdio_package(&self) -> bool {
        matches!(
            self,
            Self::Package {
                protocol: Some(ConnectorPackageProtocol::Mcp),
                mcp_transport: None | Some(ConnectorPackageMcpTransport::Stdio),
                ..
            }
        )
    }

    /// True when this transport is a package-backed Remote MCP
    /// (`streamable_http`) connector (no local command, no `allow_launch`).
    pub fn is_remote_mcp_package(&self) -> bool {
        matches!(
            self,
            Self::Package {
                protocol: Some(ConnectorPackageProtocol::Mcp),
                mcp_transport: Some(ConnectorPackageMcpTransport::StreamableHttp),
                ..
            }
        )
    }

    /// True when this transport is any package-backed MCP connector
    /// (either `stdio` or `streamable_http`).
    pub fn is_mcp_package(&self) -> bool {
        matches!(
            self,
            Self::Package {
                protocol: Some(ConnectorPackageProtocol::Mcp),
                ..
            }
        )
    }

    /// True for any connector that runs over the MCP protocol (manual MCP,
    /// MCP stdio package, or Remote MCP `streamable_http` package).
    pub fn supports_mcp(&self) -> bool {
        self.is_mcp() || self.is_mcp_package()
    }

    /// True for MCP connectors that support inbound event subscriptions.
    /// Remote MCP v1 packages declare `permissions: [tools]` only and do not
    /// expose event subscriptions.
    pub fn supports_mcp_events(&self) -> bool {
        self.is_mcp() || self.is_mcp_stdio_package()
    }

    /// True when this transport is permitted to launch/connect at runtime.
    /// MCP stdio packages require explicit operator `allow_launch = true`;
    /// all other transports (including Remote MCP) do not carry a separate
    /// local launch-approval gate.
    pub fn launch_permitted(&self) -> bool {
        !self.is_mcp_stdio_package()
            || matches!(
                self,
                Self::Package {
                    allow_launch: true,
                    ..
                }
            )
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::StreamableHttp { .. } => "streamable_http",
            Self::Openapi { .. } => "openapi",
            Self::Graphql { .. } => "graphql",
            Self::Jsonrpc { .. } => "jsonrpc",
            Self::Package { .. } => "package",
        }
    }
}

/// Canonical connector-wide access row (`connectors.access[]`).
#[derive(
    Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, schemars::JsonSchema,
)]
pub struct ConnectorAccessConfigFile {
    /// Exact agent ID, or `"*"` for explicit operator-wide access.
    pub agent_id: String,
    #[serde(alias = "installation_id")]
    pub connector_id: String,
}

impl ConnectorAccessConfigFile {
    pub fn matches_agent(&self, agent_id: &str) -> bool {
        self.agent_id == "*" || self.agent_id == agent_id
    }
}

/// Effective projection source for a connector access row.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccessSource {
    Canonical,
    LegacyMigrated,
}

/// How an agent obtains effective access to a connector instance.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccessScope {
    Direct,
    Inherited,
    DirectAndInherited,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectorBindingConfigFile {
    /// Exact agent ID, or `"*"` for an explicit operator-wide grant.
    pub agent_id: String,
    #[serde(alias = "installation_id")]
    pub connector_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<McpEventBindingConfigFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

impl ConnectorBindingConfigFile {
    pub fn matches_agent(&self, agent_id: &str) -> bool {
        self.agent_id == "*" || self.agent_id == agent_id
    }
}

/// Canonical MCP event delivery capability class.
///
/// Standard `"push"` and legacy `"stream"` both use JSON-RPC `events/stream`
/// and map to the same [`McpDeliveryCapability::Stream`] capability across
/// discovery, grant checks, startup, and recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpDeliveryCapability {
    Poll,
    Stream,
}

impl McpDeliveryCapability {
    pub fn from_mode(mode: &str) -> Option<Self> {
        match mode {
            "poll" => Some(Self::Poll),
            "push" | "stream" => Some(Self::Stream),
            _ => None,
        }
    }

    pub fn is_streaming(mode: &str) -> bool {
        matches!(Self::from_mode(mode), Some(Self::Stream))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct McpEventBindingConfigFile {
    pub event_name: String,
    /// Advisory argument hints retained for compatibility and operator
    /// inspection. They do not gate subscription admission or runtime
    /// re-authorization; the event source's input schema decides which
    /// arguments are required or valid.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allowed_arguments: BTreeMap<String, Value>,
    /// Allowed delivery modes for this grant. When empty, allows `poll` and `stream`.
    // Standard `push` and legacy `stream` share the streaming capability class
    // (`McpDeliveryCapability::Stream`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_delivery: Vec<String>,
}

impl McpEventBindingConfigFile {
    /// Whether supplied arguments satisfy these advisory hints.
    ///
    /// This is not used for subscription admission; it remains available for
    /// callers that display or audit binding metadata.
    pub fn admits_arguments(&self, supplied: &serde_json::Map<String, Value>) -> bool {
        for (key, expected) in &self.allowed_arguments {
            let Some(actual) = supplied.get(key) else {
                return false;
            };
            if actual != expected {
                return false;
            }
        }
        true
    }

    pub fn allows_delivery(&self, mode: &str) -> bool {
        let Some(requested) = McpDeliveryCapability::from_mode(mode) else {
            return false;
        };
        if self.allowed_delivery.is_empty() {
            true
        } else {
            self.allowed_delivery
                .iter()
                .any(|allowed| McpDeliveryCapability::from_mode(allowed) == Some(requested))
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpEventBinding<'a> {
    pub installation_id: String,
    pub installation: &'a ConnectorInstanceConfigFile,
    poll: bool,
    stream: bool,
}

impl ResolvedMcpEventBinding<'_> {
    pub fn allows_delivery(&self, mode: &str) -> bool {
        match McpDeliveryCapability::from_mode(mode) {
            Some(McpDeliveryCapability::Poll) => self.poll,
            Some(McpDeliveryCapability::Stream) => self.stream,
            None => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct BoundMcpInstanceSummary {
    pub connector_id: String,
    pub transport: String,
    pub has_credential_profile: bool,
    pub granted_events: Vec<String>,
    pub granted_tools: Vec<String>,
    /// Effective projection source (`canonical` or `legacy_migrated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ConnectorAccessSource>,
    /// Whether access is granted directly, inherited via `"*"`, or both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_scope: Option<ConnectorAccessScope>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum McpBindingError {
    #[error("{0}")]
    SourceUnavailable(String),
    #[error("multiple MCP instances match event '{event_name}': {candidates:?}")]
    AmbiguousSource {
        event_name: String,
        candidates: Vec<String>,
    },
    #[error("{0}")]
    GrantDenied(String),
}

/// Render `{{field}}` placeholders in a header or stdio env template using a
/// Holon credential profile. Fails closed if a referenced placeholder cannot be
/// resolved.
pub fn render_credential_template(
    template: &str,
    profile: Option<&CredentialProfileFile>,
) -> Result<String> {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            return Err(anyhow!("unterminated credential template placeholder"));
        };
        let key = after_open[..end].trim();
        if key.is_empty() {
            return Err(anyhow!("empty credential template placeholder"));
        }
        let value = profile
            .and_then(|p| p.resolve_field(key))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                anyhow!("missing credential field '{key}' for MCP template expansion")
            })?;
        output.push_str(value);
        rest = &after_open[end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

#[cfg(test)]
mod tests;
