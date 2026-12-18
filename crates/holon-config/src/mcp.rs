//! Connector installation registry and per-agent operator grant configuration.
//!
//! Connector instances and bindings live in Holon's configuration
//! (`$HOLON_HOME/config.json`), while secrets live in `$HOLON_HOME/credentials.json`.
//! Agents never supply executable paths, HTTP URLs, or credential profile names.

use super::*;
use anyhow::{bail, Context};
use std::collections::BTreeSet;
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<ConnectorBindingConfigFile>,
}

#[derive(Deserialize)]
struct UnvalidatedConnectorConfigFile {
    #[serde(default, alias = "installations")]
    instances: BTreeMap<String, ConnectorInstanceConfigFile>,
    #[serde(default, alias = "grants")]
    bindings: Vec<ConnectorBindingConfigFile>,
}

impl TryFrom<UnvalidatedConnectorConfigFile> for ConnectorConfigFile {
    type Error = anyhow::Error;

    fn try_from(raw: UnvalidatedConnectorConfigFile) -> Result<Self> {
        let config = Self {
            instances: raw.instances,
            bindings: raw.bindings,
        };
        config.validate()?;
        Ok(config)
    }
}

impl ConnectorConfigFile {
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty() && self.bindings.is_empty()
    }

    /// Validate the complete registry after editing, including bindings that
    /// may have been affected by replacing an installation's transport.
    pub fn validate(&self) -> Result<()> {
        for (connector_id, installation) in &self.instances {
            installation.validate(connector_id)?;
        }
        for grant in &self.bindings {
            if !grant.events.is_empty()
                && self
                    .instances
                    .get(&grant.connector_id)
                    .is_some_and(|cfg| !cfg.transport.supports_mcp())
            {
                bail!(
                    "connector '{}' does not support event bindings (MCP only)",
                    grant.connector_id
                );
            }
        }
        Ok(())
    }

    /// Resolve a single granted installation and the delivery modes admitted
    /// by its bindings for `agent_id` and `event_name`.
    ///
    /// Enforces deterministic binding:
    /// - 0 matching granted instances -> `SourceUnavailable`
    /// - >1 matching granted instances when `installation_id` is omitted -> `AmbiguousSource`
    ///
    /// `allowed_arguments` is advisory metadata kept for compatibility and
    /// inspection; it never rejects a subscription. The event source's input
    /// schema is the authority for required and valid arguments.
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
                .filter(|cfg| cfg.enabled && cfg.transport.supports_mcp())
            else {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "MCP installation '{explicit_id}' is not configured, disabled, or not an MCP connector"
                )));
            };
            if !installation.transport.launch_permitted() {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "MCP stdio package '{explicit_id}' has not been approved for launch; approve it explicitly before launching"
                )));
            }
            let matching_grants: Vec<&McpEventBindingConfigFile> = self
                .bindings_for_agent_instance(agent_id, explicit_id)
                .flat_map(|grant| grant.events.iter())
                .filter(|ev| ev.event_name == event_name)
                .collect();
            if matching_grants.is_empty() {
                return Err(McpBindingError::SourceUnavailable(format!(
                    "agent '{agent_id}' is not granted event '{event_name}' on installation '{explicit_id}'"
                )));
            }
            let mut poll = false;
            let mut stream = false;
            for grant in matching_grants {
                poll |= grant.allows_delivery("poll");
                stream |= grant.allows_delivery("stream");
            }
            return Ok(ResolvedMcpEventBinding {
                installation_id: explicit_id.to_string(),
                installation,
                poll,
                stream,
            });
        }

        let mut candidate_ids = BTreeSet::new();
        for grant in self.bindings.iter().filter(|g| g.matches_agent(agent_id)) {
            if !self.instances.get(&grant.connector_id).is_some_and(|cfg| {
                cfg.enabled && cfg.transport.supports_mcp() && cfg.transport.launch_permitted()
            }) {
                continue;
            }
            if grant.events.iter().any(|ev| ev.event_name == event_name) {
                candidate_ids.insert(grant.connector_id.clone());
            }
        }

        match candidate_ids.len() {
            0 => Err(McpBindingError::SourceUnavailable(format!(
                "no granted MCP installation offers event '{event_name}' for agent '{agent_id}'"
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

    /// Resolve an operator-granted installation and check whether `tool_name`
    /// is granted for `agent_id`.
    pub fn resolve_tool_binding<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
        tool_name: &str,
    ) -> std::result::Result<&'a ConnectorInstanceConfigFile, McpBindingError> {
        let installation_id = installation_id.trim();
        let tool_name = tool_name.trim();
        let Some(installation) = self
            .instances
            .get(installation_id)
            .filter(|cfg| cfg.enabled)
        else {
            return Err(McpBindingError::SourceUnavailable(format!(
                "MCP installation '{installation_id}' is not configured or disabled"
            )));
        };
        let granted = self
            .bindings_for_agent_instance(agent_id, installation_id)
            .any(|grant| {
                grant
                    .tools
                    .iter()
                    .any(|allowed| allowed == "*" || allowed == tool_name)
            });
        if !granted {
            return Err(McpBindingError::GrantDenied(format!(
                "agent '{agent_id}' is not granted tool '{tool_name}' on installation '{installation_id}'"
            )));
        }
        if !installation.transport.launch_permitted() {
            return Err(McpBindingError::SourceUnavailable(format!(
                "MCP stdio package '{installation_id}' has not been approved for launch; approve it explicitly before launching"
            )));
        }
        Ok(installation)
    }

    /// Return the granted installation and the filter of allowed tool names for
    /// `agent_id`. `None` filter means the operator explicitly granted `"*"`.
    pub fn resolve_tool_list_binding<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
    ) -> std::result::Result<
        (&'a ConnectorInstanceConfigFile, Option<BTreeSet<String>>),
        McpBindingError,
    > {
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
        let mut any_grant = false;
        let mut wildcard = false;
        let mut allowed = BTreeSet::new();
        for grant in self.bindings_for_agent_instance(agent_id, installation_id) {
            if !grant.tools.is_empty() {
                any_grant = true;
            }
            for tool in &grant.tools {
                if tool == "*" {
                    wildcard = true;
                } else {
                    allowed.insert(tool.clone());
                }
            }
        }
        if !any_grant {
            return Err(McpBindingError::GrantDenied(format!(
                "agent '{agent_id}' has no tool bindings on installation '{installation_id}'"
            )));
        }
        if !installation.transport.launch_permitted() {
            return Err(McpBindingError::SourceUnavailable(format!(
                "MCP stdio package '{installation_id}' has not been approved for launch; approve it explicitly before launching"
            )));
        }
        Ok((installation, if wildcard { None } else { Some(allowed) }))
    }

    /// List enabled instances for which `agent_id` has at least one event or tool grant.
    pub fn list_bound_instances(&self, agent_id: &str) -> Vec<BoundMcpInstanceSummary> {
        let mut by_id: BTreeMap<String, BoundMcpInstanceSummary> = BTreeMap::new();
        for grant in self.bindings.iter().filter(|g| g.matches_agent(agent_id)) {
            let Some(installation) = self
                .instances
                .get(&grant.connector_id)
                .filter(|cfg| cfg.enabled && cfg.transport.launch_permitted())
            else {
                continue;
            };
            let supports_events = installation.transport.supports_mcp();
            if grant.tools.is_empty() && (!supports_events || grant.events.is_empty()) {
                continue;
            }
            let entry = by_id.entry(grant.connector_id.clone()).or_insert_with(|| {
                BoundMcpInstanceSummary {
                    connector_id: grant.connector_id.clone(),
                    transport: installation.transport.kind_str().to_string(),
                    has_credential_profile: installation.credential_profile.is_some(),
                    granted_events: Vec::new(),
                    granted_tools: Vec::new(),
                }
            });
            if supports_events {
                for ev in &grant.events {
                    if !entry.granted_events.contains(&ev.event_name) {
                        entry.granted_events.push(ev.event_name.clone());
                    }
                }
            }
            for tool in &grant.tools {
                if !entry.granted_tools.contains(tool) {
                    entry.granted_tools.push(tool.clone());
                }
            }
        }
        by_id.into_values().collect()
    }

    /// Return the canonical sorted list of effective event grants
    /// `(event_name, allows_poll, allows_stream)` for `(agent_id, installation_id)`,
    /// combining exact-agent and wildcard bindings.
    pub fn effective_event_grants(
        &self,
        agent_id: &str,
        installation_id: &str,
    ) -> Vec<(String, bool, bool)> {
        let mut by_event: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for binding in self.bindings_for_agent_instance(agent_id, installation_id) {
            for ev in &binding.events {
                let entry = by_event
                    .entry(ev.event_name.clone())
                    .or_insert((false, false));
                entry.0 |= ev.allows_delivery("poll");
                entry.1 |= ev.allows_delivery("stream");
            }
        }
        by_event
            .into_iter()
            .map(|(event_name, (poll, stream))| (event_name, poll, stream))
            .collect()
    }

    /// Returns true when `agent_id` has an explicit per-agent binding row on
    /// `installation_id` (rather than inheriting solely from a `"*"` wildcard).
    pub fn has_exact_agent_binding(&self, agent_id: &str, installation_id: &str) -> bool {
        self.bindings
            .iter()
            .any(|b| b.connector_id == installation_id && b.agent_id == agent_id)
    }

    fn bindings_for_agent_instance<'a, 'b>(
        &'a self,
        agent_id: &'b str,
        installation_id: &'b str,
    ) -> impl Iterator<Item = &'a ConnectorBindingConfigFile> + 'b
    where
        'a: 'b,
    {
        self.bindings
            .iter()
            .filter(move |g| g.connector_id == installation_id && g.matches_agent(agent_id))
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

/// Protocol targeted by an installed connector package (stage 5 of #5351).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorPackageProtocol {
    Openapi3,
    Mcp,
}

impl ConnectorPackageProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openapi3 => "openapi3",
            Self::Mcp => "mcp",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "openapi3" => Some(Self::Openapi3),
            "mcp" => Some(Self::Mcp),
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
                config,
                allow_launch,
                ..
            } => {
                ConnectorPackageSource::validate_package_id(id)
                    .with_context(|| format!("connector '{connector_id}'"))?;
                ConnectorPackageSource::validate_package_version(version)
                    .with_context(|| format!("connector '{connector_id}'"))?;
                if *protocol != Some(ConnectorPackageProtocol::Mcp) {
                    if !config.is_empty() {
                        bail!("connector '{connector_id}' does not support package config (MCP package only)");
                    }
                    if *allow_launch {
                        bail!("connector '{connector_id}' does not support allow_launch (MCP package only)");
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
    /// `$HOLON_HOME/connector-packages/{official,custom}/<id>/<version>/`
    /// (stage 2 OpenAPI and stage 5 MCP stdio of #5351). The runtime resolves
    /// it only through the locally locked definition and never falls back to
    /// the catalog origin.
    Package {
        source: ConnectorPackageSource,
        /// Connector package id from the catalog.
        id: String,
        /// Exact locked package version; upgrades and rollbacks switch this
        /// only through an explicit, confirmed configuration transaction.
        version: String,
        /// Protocol of the pinned package (`openapi3` or `mcp`). Omitted on
        /// legacy stage-2 OpenAPI instances (treated as `openapi3`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<ConnectorPackageProtocol>,
        /// Typed configuration values for MCP stdio packages, validated
        /// against the package manifest. Must stay empty for OpenAPI packages.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        config: BTreeMap<String, String>,
        /// Explicit operator approval to launch the declared local stdio
        /// command of an MCP package instance. Defaults to false: browsing,
        /// installing, and configuring never launch the command. Must stay
        /// false for OpenAPI packages.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_launch: bool,
    },
}

impl ConnectorTransportConfigFile {
    /// Manual MCP transports (`stdio` and `streamable_http`).
    pub fn is_mcp(&self) -> bool {
        matches!(self, Self::Stdio { .. } | Self::StreamableHttp { .. })
    }

    /// True when this transport is a package-backed MCP stdio connector.
    pub fn is_mcp_package(&self) -> bool {
        matches!(
            self,
            Self::Package {
                protocol: Some(ConnectorPackageProtocol::Mcp),
                ..
            }
        )
    }

    /// True for any connector that runs over the MCP protocol (manual MCP or
    /// an MCP stdio package).
    pub fn supports_mcp(&self) -> bool {
        self.is_mcp() || self.is_mcp_package()
    }

    /// True when this transport is permitted to launch/connect at runtime.
    /// MCP stdio packages require explicit operator `allow_launch = true`;
    /// all other transports do not carry a separate launch-approval gate.
    pub fn launch_permitted(&self) -> bool {
        !self.is_mcp_package()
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
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_connector_config_reads_toml_and_json_and_writes_new_keys() {
        let legacy_toml = r#"
[mcp.installations.demo]
transport = "streamable_http"
url = "https://example.test/mcp"

[[mcp.grants]]
agent_id = "reader"
installation_id = "demo"
tools = ["list"]
"#;
        let legacy_json = json!({
            "mcp": {
                "installations": {
                    "demo": { "transport": "streamable_http", "url": "https://example.test/mcp" }
                },
                "grants": [{ "agent_id": "reader", "installation_id": "demo", "tools": ["list"] }]
            }
        });
        let from_toml: HolonConfigFile = toml::from_str(legacy_toml).unwrap();
        let from_json: HolonConfigFile = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(from_toml.connectors, from_json.connectors);
        assert!(from_toml
            .connectors
            .resolve_tool_binding("reader", "demo", "list")
            .is_ok());
        assert!(from_toml
            .connectors
            .resolve_tool_binding("other", "demo", "list")
            .is_err());
        let json = serde_json::to_value(&from_json).unwrap();
        assert!(json.get("mcp").is_none());
        let binding = &json["connectors"]["bindings"][0];
        assert_eq!(binding["connector_id"], "demo");
        assert!(binding.get("installation_id").is_none());
        let toml = toml::to_string(&from_toml).unwrap();
        assert!(toml.contains("[connectors.instances.demo]"));
        assert!(toml.contains("connector_id = \"demo\""));
        assert!(!toml.contains("installation_id"));
    }

    #[test]
    fn connector_registry_rejects_invalid_transport_options() {
        let valid = json!({
            "transport": "openapi",
            "url": "https://example.test/api",
            "schema_url": "file:///operator/approved-schema.json",
            "headers": {"X-Api-Version": "1"},
            "idle_ttl_secs": 0
        });
        let deserialize = |install: Value| {
            serde_json::from_value::<ConnectorConfigFile>(json!({
                "installations": { "demo": install }
            }))
        };
        assert!(deserialize(valid.clone()).is_ok());

        for (field, invalid) in [
            ("url", json!("ftp://example.test/api")),
            ("url", json!("https://example.test/api#fragment")),
            ("url", json!("https://user:fixture@example.test/api")),
            ("schema_url", json!("relative/schema.json")),
            ("schema_url", json!("https://example.test/schema#fragment")),
            ("headers", json!({"": "v"})),
            ("headers", json!({"X-Version": "line\r\nbreak"})),
            ("env", json!({"K": "V"})),
            ("idle_ttl_secs", json!(1)),
            ("exclusive_keys", json!(["resource"])),
            ("session_scope", json!("shared")),
            ("poll_scope", json!("shared")),
        ] {
            let mut raw = valid.clone();
            raw[field] = invalid;
            assert!(deserialize(raw).is_err(), "accepted invalid {field}");
        }

        for transport in ["openapi", "graphql", "jsonrpc"] {
            let parsed = serde_json::from_value::<ConnectorConfigFile>(json!({
                "installations": { "demo": { "transport": transport, "url": "https://example.test" } },
                "grants": [{ "agent_id": "reader", "connector_id": "demo", "events": [{"event_name": "changed"}] }]
            }));
            assert!(parsed.unwrap_err().to_string().contains("MCP only"));
        }
    }

    fn sample_config() -> ConnectorConfigFile {
        let mut cfg = ConnectorConfigFile::default();
        cfg.instances.insert(
            "github-work".into(),
            ConnectorInstanceConfigFile {
                enabled: true,
                description: None,
                transport: ConnectorTransportConfigFile::StreamableHttp {
                    url: "https://mcp.work.example/mcp".into(),
                },
                credential_profile: Some("github-work".into()),
                env: BTreeMap::new(),
                min_poll_interval_ms: None,
                connect_timeout_ms: None,
                request_timeout_ms: None,
                close_timeout_ms: None,
                idle_ttl_secs: None,
                session_scope: None,
                poll_scope: None,
                exclusive_keys: Vec::new(),
            },
        );
        cfg.instances.insert(
            "github-personal".into(),
            ConnectorInstanceConfigFile {
                enabled: true,
                description: None,
                transport: ConnectorTransportConfigFile::Stdio {
                    program: "/usr/local/bin/github-mcp".into(),
                    args: vec!["--stdio".into()],
                },
                credential_profile: Some("github-personal".into()),
                env: BTreeMap::from([("GITHUB_TOKEN".into(), "{{secret}}".into())]),
                min_poll_interval_ms: Some(2_000),
                connect_timeout_ms: None,
                request_timeout_ms: None,
                close_timeout_ms: None,
                idle_ttl_secs: None,
                session_scope: None,
                poll_scope: None,
                exclusive_keys: Vec::new(),
            },
        );
        cfg.bindings.push(ConnectorBindingConfigFile {
            agent_id: "agent-1".into(),
            connector_id: "github-work".into(),
            events: vec![McpEventBindingConfigFile {
                event_name: "github.repo.events".into(),
                allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
                allowed_delivery: vec!["poll".into()],
            }],
            tools: vec!["get_pr".into()],
        });
        cfg.bindings.push(ConnectorBindingConfigFile {
            agent_id: "agent-1".into(),
            connector_id: "github-personal".into(),
            events: vec![McpEventBindingConfigFile {
                event_name: "github.repo.events".into(),
                allowed_arguments: BTreeMap::from([("repo".into(), json!("me/personal"))]),
                allowed_delivery: Vec::new(),
            }],
            tools: vec![],
        });
        cfg
    }

    #[test]
    fn overlapping_installations_return_ambiguous_source_until_explicitly_selected() {
        let cfg = sample_config();
        let args = json!({ "repo": "holon-run/holon" })
            .as_object()
            .unwrap()
            .clone();
        let err = cfg
            .resolve_event_binding("agent-1", None, "github.repo.events", &args)
            .unwrap_err();
        assert_eq!(
            err,
            McpBindingError::AmbiguousSource {
                event_name: "github.repo.events".into(),
                candidates: vec!["github-personal".into(), "github-work".into()],
            }
        );

        let resolved = cfg
            .resolve_event_binding("agent-1", Some("github-work"), "github.repo.events", &args)
            .expect("explicit installation binds");
        assert_eq!(resolved.installation_id, "github-work");
    }

    #[test]
    fn event_delivery_is_the_union_of_all_grants_for_the_event() {
        let mut cfg = sample_config();
        let event_name = "github.repo.events";
        let agent_id = "agent-1";
        let installation_id = "github-work";
        let exact = cfg
            .bindings
            .iter_mut()
            .find(|grant| grant.agent_id == agent_id && grant.connector_id == installation_id)
            .unwrap();
        exact.events[0].allowed_delivery = vec!["poll".into()];
        let mut wildcard = exact.clone();
        wildcard.agent_id = "*".into();
        // Advisory arguments do not exclude a grant from the delivery union.
        wildcard.events[0].allowed_arguments =
            BTreeMap::from([("repo".into(), json!("other/repo"))]);
        wildcard.events[0].allowed_delivery = vec!["stream".into()];
        cfg.bindings.push(wildcard);

        let args = json!({ "repo": "holon-run/holon" });
        for _ in 0..2 {
            let resolved = cfg
                .resolve_event_binding(
                    agent_id,
                    Some(installation_id),
                    event_name,
                    args.as_object().unwrap(),
                )
                .unwrap();
            assert!(resolved.allows_delivery("poll"));
            assert!(resolved.allows_delivery("stream"));
            cfg.bindings.reverse();
        }
    }

    #[test]
    fn binding_for_repo_a_admits_subscription_for_repo_b() {
        let cfg = sample_config();
        let args = json!({ "repo": "other/repo" });
        let resolved = cfg
            .resolve_event_binding(
                "agent-1",
                Some("github-work"),
                "github.repo.events",
                args.as_object().unwrap(),
            )
            .expect("advisory allowed_arguments must not block the subscription");
        assert_eq!(resolved.installation_id, "github-work");
        assert_eq!(
            cfg.bindings[0].events[0].allowed_arguments.get("repo"),
            Some(&json!("holon-run/holon"))
        );
    }

    #[test]
    fn advisory_argument_hints_do_not_gate_subscription_admission() {
        let cfg = sample_config();
        for args in [
            json!({ "repo": "other/repo" }),
            json!({ "repo": "*" }),
            json!({}),
            json!({ "repo": "holon-run/holon", "state": "open" }),
        ] {
            let resolved = cfg
                .resolve_event_binding(
                    "agent-1",
                    Some("github-work"),
                    "github.repo.events",
                    args.as_object().unwrap(),
                )
                .expect("advisory hints must not reject subscription arguments");
            assert_eq!(resolved.installation_id, "github-work");
        }
    }

    #[test]
    fn unbound_event_and_delivery_mode_remain_denied() {
        let cfg = sample_config();
        let args = json!({ "repo": "holon-run/holon" });
        assert!(matches!(
            cfg.resolve_event_binding(
                "agent-2",
                Some("github-work"),
                "github.repo.events",
                args.as_object().unwrap(),
            ),
            Err(McpBindingError::SourceUnavailable(_))
        ));
        assert!(matches!(
            cfg.resolve_event_binding(
                "agent-1",
                Some("github-work"),
                "github.other.events",
                args.as_object().unwrap(),
            ),
            Err(McpBindingError::SourceUnavailable(_))
        ));
        let resolved = cfg
            .resolve_event_binding(
                "agent-1",
                Some("github-work"),
                "github.repo.events",
                args.as_object().unwrap(),
            )
            .unwrap();
        assert!(resolved.allows_delivery("poll"));
        assert!(!resolved.allows_delivery("stream"));
    }

    #[test]
    fn tool_grant_is_fail_closed() {
        let cfg = sample_config();
        assert!(cfg
            .resolve_tool_binding("agent-1", "github-work", "get_pr")
            .is_ok());
        assert!(matches!(
            cfg.resolve_tool_binding("agent-1", "github-work", "delete_repo"),
            Err(McpBindingError::GrantDenied(_))
        ));
        assert!(matches!(
            cfg.resolve_tool_binding("agent-2", "github-work", "get_pr"),
            Err(McpBindingError::GrantDenied(_))
        ));
    }

    #[test]
    fn credential_template_expands_and_fails_closed_on_missing_field() {
        let mut profile =
            CredentialProfileFile::new(CredentialKind::BearerToken, "ghp_secret".into());
        profile.fields.insert("app_id".into(), "cli_abc".into());
        assert_eq!(
            render_credential_template("Bearer {{secret}} ({{app_id}})", Some(&profile)).unwrap(),
            "Bearer ghp_secret (cli_abc)"
        );
        assert!(render_credential_template("{{missing}}", Some(&profile)).is_err());
        assert!(render_credential_template("plain-value", None).unwrap() == "plain-value");
    }

    #[test]
    fn session_pool_fields_default_to_ephemeral_per_agent_and_validate_exclusive_keys() {
        let raw = json!({
            "transport": "stdio",
            "program": "/usr/local/bin/playwright-mcp"
        });
        let parsed: ConnectorInstanceConfigFile = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed.idle_ttl_secs(), 0);
        assert_eq!(parsed.session_scope(), McpSessionScope::PerAgent);
        assert!(!parsed.forces_isolated_polling());
        assert!(serde_json::to_value(&parsed)
            .unwrap()
            .get("poll_scope")
            .is_none());

        // Legacy `shared` reads cleanly, does not isolate, and omits `poll_scope` on write.
        let mut legacy_shared: ConnectorInstanceConfigFile = serde_json::from_value(json!({
            "transport": "stdio",
            "program": "/usr/local/bin/playwright-mcp",
            "poll_scope": "shared"
        }))
        .unwrap();
        assert_eq!(legacy_shared.session_scope(), McpSessionScope::PerAgent);
        assert!(!legacy_shared.forces_isolated_polling());
        assert!(serde_json::to_value(&legacy_shared)
            .unwrap()
            .get("poll_scope")
            .is_none());
        legacy_shared.poll_scope = Some(McpSessionScope::PerAgent);
        assert!(legacy_shared.forces_isolated_polling());
        assert_eq!(
            serde_json::to_value(&legacy_shared).unwrap()["poll_scope"],
            "per_agent"
        );
        // Legacy explicit `per_agent` round-trips without silently relaxing isolation.
        let round_tripped: ConnectorInstanceConfigFile =
            serde_json::from_value(serde_json::to_value(&legacy_shared).unwrap()).unwrap();
        assert!(round_tripped.forces_isolated_polling());
        assert!(parsed.exclusive_keys.is_empty());
        assert!(parsed.validate("playwright").is_ok());

        let pooled_raw = json!({
            "transport": "stdio",
            "program": "/usr/local/bin/playwright-mcp",
            "idle_ttl_secs": 300,
            "session_scope": "shared",
            "exclusive_keys": ["chrome-profile:/tmp/profile-a"]
        });
        let pooled: ConnectorInstanceConfigFile = serde_json::from_value(pooled_raw).unwrap();
        assert_eq!(pooled.idle_ttl_secs(), 300);
        assert_eq!(pooled.session_scope(), McpSessionScope::Shared);
        assert!(!pooled.forces_isolated_polling());
        assert_eq!(pooled.exclusive_keys, vec!["chrome-profile:/tmp/profile-a"]);
        assert!(pooled.validate("playwright").is_ok());

        let mut bad = pooled.clone();
        bad.exclusive_keys = vec!["   ".into()];
        assert!(bad.validate("playwright").is_err());
        bad.exclusive_keys = vec!["line1\nline2".into()];
        assert!(bad.validate("playwright").is_err());
    }
}
