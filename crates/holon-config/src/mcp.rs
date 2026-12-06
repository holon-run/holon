//! MCP plugin installation registry and per-agent operator grant configuration.
//!
//! All MCP plugin installations and grants live in Holon's configuration
//! (`$HOLON_HOME/config.toml`), while secrets live in `$HOLON_HOME/credentials.json`.
//! Agents never supply executable paths, HTTP URLs, or credential profile names.

use super::*;
use std::collections::BTreeSet;
use thiserror::Error;
use url::Url;

mod grant_edit;

pub const DEFAULT_MCP_MIN_POLL_INTERVAL_MS: u64 = 1_000;
pub const DEFAULT_MCP_CONNECT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MCP_REQUEST_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MCP_CLOSE_TIMEOUT_MS: u64 = 5_000;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct McpConfigFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub installations: BTreeMap<String, McpInstallationConfigFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<McpAgentGrantConfigFile>,
}

impl McpConfigFile {
    pub fn is_empty(&self) -> bool {
        self.installations.is_empty() && self.grants.is_empty()
    }

    /// Resolve a single granted installation and the delivery modes admitted
    /// by its grants for `agent_id` and the supplied arguments.
    ///
    /// Enforces deterministic binding:
    /// - 0 matching granted installations -> `SourceUnavailable`
    /// - >1 matching granted installations when `installation_id` is omitted -> `AmbiguousSource`
    /// - constrained `allowed_arguments` missing or mismatched -> `GrantDenied`
    pub fn resolve_event_grant<'a>(
        &'a self,
        agent_id: &str,
        installation_id: Option<&str>,
        event_name: &str,
        arguments: &serde_json::Map<String, Value>,
    ) -> std::result::Result<ResolvedMcpEventGrant<'a>, McpGrantError> {
        let event_name = event_name.trim();
        if event_name.is_empty() {
            return Err(McpGrantError::GrantDenied(
                "event_name must not be empty".to_string(),
            ));
        }

        if let Some(explicit_id) = installation_id {
            let explicit_id = explicit_id.trim();
            let Some(installation) = self
                .installations
                .get(explicit_id)
                .filter(|cfg| cfg.enabled)
            else {
                return Err(McpGrantError::SourceUnavailable(format!(
                    "MCP installation '{explicit_id}' is not configured or disabled"
                )));
            };
            let matching_grants: Vec<&McpEventGrantConfigFile> = self
                .grants_for_agent_installation(agent_id, explicit_id)
                .flat_map(|grant| grant.events.iter())
                .filter(|ev| ev.event_name == event_name)
                .collect();
            if matching_grants.is_empty() {
                return Err(McpGrantError::SourceUnavailable(format!(
                    "agent '{agent_id}' is not granted event '{event_name}' on installation '{explicit_id}'"
                )));
            }
            let mut matching_arguments = matching_grants
                .into_iter()
                .filter(|grant| grant.admits_arguments(arguments))
                .peekable();
            if matching_arguments.peek().is_none() {
                return Err(McpGrantError::GrantDenied(format!(
                    "subscription arguments for '{event_name}' on '{explicit_id}' are outside operator grant"
                )));
            }
            let mut poll = false;
            let mut stream = false;
            for grant in matching_arguments {
                poll |= grant.allows_delivery("poll");
                stream |= grant.allows_delivery("stream");
            }
            return Ok(ResolvedMcpEventGrant {
                installation_id: explicit_id.to_string(),
                installation,
                poll,
                stream,
            });
        }

        let mut candidate_ids = BTreeSet::new();
        for grant in self.grants.iter().filter(|g| g.matches_agent(agent_id)) {
            if !self
                .installations
                .get(&grant.installation_id)
                .is_some_and(|cfg| cfg.enabled)
            {
                continue;
            }
            if grant.events.iter().any(|ev| ev.event_name == event_name) {
                candidate_ids.insert(grant.installation_id.clone());
            }
        }

        match candidate_ids.len() {
            0 => Err(McpGrantError::SourceUnavailable(format!(
                "no granted MCP installation offers event '{event_name}' for agent '{agent_id}'"
            ))),
            1 => {
                let only_id = candidate_ids.into_iter().next().unwrap();
                self.resolve_event_grant(agent_id, Some(&only_id), event_name, arguments)
            }
            _ => Err(McpGrantError::AmbiguousSource {
                event_name: event_name.to_string(),
                candidates: candidate_ids.into_iter().collect(),
            }),
        }
    }

    /// Resolve an operator-granted installation and check whether `tool_name`
    /// is granted for `agent_id`.
    pub fn resolve_tool_grant<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
        tool_name: &str,
    ) -> std::result::Result<&'a McpInstallationConfigFile, McpGrantError> {
        let installation_id = installation_id.trim();
        let tool_name = tool_name.trim();
        let Some(installation) = self
            .installations
            .get(installation_id)
            .filter(|cfg| cfg.enabled)
        else {
            return Err(McpGrantError::SourceUnavailable(format!(
                "MCP installation '{installation_id}' is not configured or disabled"
            )));
        };
        let granted = self
            .grants_for_agent_installation(agent_id, installation_id)
            .any(|grant| {
                grant
                    .tools
                    .iter()
                    .any(|allowed| allowed == "*" || allowed == tool_name)
            });
        if !granted {
            return Err(McpGrantError::GrantDenied(format!(
                "agent '{agent_id}' is not granted tool '{tool_name}' on installation '{installation_id}'"
            )));
        }
        Ok(installation)
    }

    /// Return the granted installation and the filter of allowed tool names for
    /// `agent_id`. `None` filter means the operator explicitly granted `"*"`.
    pub fn resolve_tool_list_grant<'a>(
        &'a self,
        agent_id: &str,
        installation_id: &str,
    ) -> std::result::Result<(&'a McpInstallationConfigFile, Option<BTreeSet<String>>), McpGrantError>
    {
        let installation_id = installation_id.trim();
        let Some(installation) = self
            .installations
            .get(installation_id)
            .filter(|cfg| cfg.enabled)
        else {
            return Err(McpGrantError::SourceUnavailable(format!(
                "MCP installation '{installation_id}' is not configured or disabled"
            )));
        };
        let mut any_grant = false;
        let mut wildcard = false;
        let mut allowed = BTreeSet::new();
        for grant in self.grants_for_agent_installation(agent_id, installation_id) {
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
            return Err(McpGrantError::GrantDenied(format!(
                "agent '{agent_id}' has no tool grants on installation '{installation_id}'"
            )));
        }
        Ok((installation, if wildcard { None } else { Some(allowed) }))
    }

    /// List enabled installations for which `agent_id` has at least one event or tool grant.
    pub fn list_granted_installations(&self, agent_id: &str) -> Vec<GrantedMcpInstallationSummary> {
        let mut by_id: BTreeMap<String, GrantedMcpInstallationSummary> = BTreeMap::new();
        for grant in self.grants.iter().filter(|g| g.matches_agent(agent_id)) {
            let Some(installation) = self
                .installations
                .get(&grant.installation_id)
                .filter(|cfg| cfg.enabled)
            else {
                continue;
            };
            let entry = by_id
                .entry(grant.installation_id.clone())
                .or_insert_with(|| GrantedMcpInstallationSummary {
                    installation_id: grant.installation_id.clone(),
                    transport: installation.transport.kind_str().to_string(),
                    has_credential_profile: installation.credential_profile.is_some(),
                    granted_events: Vec::new(),
                    granted_tools: Vec::new(),
                });
            for ev in &grant.events {
                if !entry.granted_events.contains(&ev.event_name) {
                    entry.granted_events.push(ev.event_name.clone());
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

    fn grants_for_agent_installation<'a, 'b>(
        &'a self,
        agent_id: &'b str,
        installation_id: &'b str,
    ) -> impl Iterator<Item = &'a McpAgentGrantConfigFile> + 'b
    where
        'a: 'b,
    {
        self.grants
            .iter()
            .filter(move |g| g.installation_id == installation_id && g.matches_agent(agent_id))
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum McpSessionScope {
    #[default]
    PerAgent,
    Shared,
}

impl McpSessionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerAgent => "per_agent",
            Self::Shared => "shared",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpInstallationConfigFile {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub transport: McpTransportConfigFile,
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
    /// Optional exclusive resource conflict keys forwarded to `uxc_mcp::McpSessionPolicy`.
    /// When another pooled session holds an overlapping key, it is evicted before connecting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive_keys: Vec<String>,
}

impl McpInstallationConfigFile {
    pub fn validate(&self, installation_id: &str) -> Result<()> {
        let trimmed = installation_id.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            || matches!(trimmed, "." | "..")
        {
            return Err(anyhow!("invalid MCP installation id '{installation_id}'"));
        }
        match &self.transport {
            McpTransportConfigFile::Stdio { program, .. } => {
                if program.trim().is_empty() {
                    return Err(anyhow!(
                        "MCP stdio installation '{installation_id}' requires non-empty program"
                    ));
                }
            }
            McpTransportConfigFile::StreamableHttp { url } => {
                let parsed = Url::parse(url).map_err(|_| {
                    anyhow!("MCP streamable_http installation '{installation_id}' has invalid url")
                })?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.fragment().is_some()
                {
                    return Err(anyhow!(
                        "MCP streamable_http installation '{installation_id}' url must be http/https without embedded credentials or fragment"
                    ));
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
                    "MCP installation '{installation_id}' contains invalid exclusive_key"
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransportConfigFile {
    Stdio {
        program: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    StreamableHttp {
        url: String,
    },
}

impl McpTransportConfigFile {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::StreamableHttp { .. } => "streamable_http",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpAgentGrantConfigFile {
    /// Exact agent ID, or `"*"` for an explicit operator-wide grant.
    pub agent_id: String,
    pub installation_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<McpEventGrantConfigFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

impl McpAgentGrantConfigFile {
    pub fn matches_agent(&self, agent_id: &str) -> bool {
        self.agent_id == "*" || self.agent_id == agent_id
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpEventGrantConfigFile {
    pub event_name: String,
    /// Required exact argument constraints. Every constrained key must be
    /// present and equal in the subscription arguments; omitted keys or
    /// wildcard strings are rejected fail-closed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allowed_arguments: BTreeMap<String, Value>,
    /// Allowed delivery modes for this grant. When empty, allows `poll` and `stream`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_delivery: Vec<String>,
}

impl McpEventGrantConfigFile {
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
        if self.allowed_delivery.is_empty() {
            matches!(mode, "poll" | "stream")
        } else {
            self.allowed_delivery.iter().any(|allowed| allowed == mode)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpEventGrant<'a> {
    pub installation_id: String,
    pub installation: &'a McpInstallationConfigFile,
    poll: bool,
    stream: bool,
}

impl ResolvedMcpEventGrant<'_> {
    pub fn allows_delivery(&self, mode: &str) -> bool {
        match mode {
            "poll" => self.poll,
            "stream" => self.stream,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct GrantedMcpInstallationSummary {
    pub installation_id: String,
    pub transport: String,
    pub has_credential_profile: bool,
    pub granted_events: Vec<String>,
    pub granted_tools: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum McpGrantError {
    #[error("{0}")]
    SourceUnavailable(String),
    #[error("multiple MCP installations match event '{event_name}': {candidates:?}")]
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

    fn sample_config() -> McpConfigFile {
        let mut cfg = McpConfigFile::default();
        cfg.installations.insert(
            "github-work".into(),
            McpInstallationConfigFile {
                enabled: true,
                description: None,
                transport: McpTransportConfigFile::StreamableHttp {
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
                exclusive_keys: Vec::new(),
            },
        );
        cfg.installations.insert(
            "github-personal".into(),
            McpInstallationConfigFile {
                enabled: true,
                description: None,
                transport: McpTransportConfigFile::Stdio {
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
                exclusive_keys: Vec::new(),
            },
        );
        cfg.grants.push(McpAgentGrantConfigFile {
            agent_id: "agent-1".into(),
            installation_id: "github-work".into(),
            events: vec![McpEventGrantConfigFile {
                event_name: "github.repo.events".into(),
                allowed_arguments: BTreeMap::from([("repo".into(), json!("holon-run/holon"))]),
                allowed_delivery: vec!["poll".into()],
            }],
            tools: vec!["get_pr".into()],
        });
        cfg.grants.push(McpAgentGrantConfigFile {
            agent_id: "agent-1".into(),
            installation_id: "github-personal".into(),
            events: vec![McpEventGrantConfigFile {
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
            .resolve_event_grant("agent-1", None, "github.repo.events", &args)
            .unwrap_err();
        assert_eq!(
            err,
            McpGrantError::AmbiguousSource {
                event_name: "github.repo.events".into(),
                candidates: vec!["github-personal".into(), "github-work".into()],
            }
        );

        let resolved = cfg
            .resolve_event_grant("agent-1", Some("github-work"), "github.repo.events", &args)
            .expect("explicit installation binds");
        assert_eq!(resolved.installation_id, "github-work");
    }

    #[test]
    fn event_delivery_is_the_union_only_of_grants_that_allow_the_arguments() {
        let mut cfg = sample_config();
        let event_name = "github.repo.events";
        let agent_id = "agent-1";
        let installation_id = "github-work";
        let exact = cfg
            .grants
            .iter_mut()
            .find(|grant| grant.agent_id == agent_id && grant.installation_id == installation_id)
            .unwrap();
        exact.events[0].allowed_delivery = vec!["poll".into()];
        let mut wildcard = exact.clone();
        wildcard.agent_id = "*".into();
        wildcard.events[0].allowed_arguments =
            BTreeMap::from([("repo".into(), json!("other/repo"))]);
        wildcard.events[0].allowed_delivery = vec!["stream".into()];
        cfg.grants.push(wildcard);

        let args = json!({ "repo": "holon-run/holon" });
        for matching_wildcard in [false, true] {
            if matching_wildcard {
                let wildcard = cfg
                    .grants
                    .iter_mut()
                    .find(|grant| grant.agent_id == "*")
                    .unwrap();
                wildcard.events[0].allowed_arguments.clear();
            }
            for _ in 0..2 {
                let resolved = cfg
                    .resolve_event_grant(
                        agent_id,
                        Some(installation_id),
                        event_name,
                        args.as_object().unwrap(),
                    )
                    .unwrap();
                assert!(resolved.allows_delivery("poll"));
                assert_eq!(resolved.allows_delivery("stream"), matching_wildcard);
                cfg.grants.reverse();
            }
        }
    }

    #[test]
    fn argument_grant_rejects_ungranted_repo_wildcard_and_missing_key() {
        let cfg = sample_config();
        for bad in [
            json!({ "repo": "other/repo" }),
            json!({ "repo": "*" }),
            json!({}),
        ] {
            let err = cfg
                .resolve_event_grant(
                    "agent-1",
                    Some("github-work"),
                    "github.repo.events",
                    bad.as_object().unwrap(),
                )
                .unwrap_err();
            assert!(matches!(err, McpGrantError::GrantDenied(_)));
        }
    }

    #[test]
    fn tool_grant_is_fail_closed() {
        let cfg = sample_config();
        assert!(cfg
            .resolve_tool_grant("agent-1", "github-work", "get_pr")
            .is_ok());
        assert!(matches!(
            cfg.resolve_tool_grant("agent-1", "github-work", "delete_repo"),
            Err(McpGrantError::GrantDenied(_))
        ));
        assert!(matches!(
            cfg.resolve_tool_grant("agent-2", "github-work", "get_pr"),
            Err(McpGrantError::GrantDenied(_))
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
        let parsed: McpInstallationConfigFile = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed.idle_ttl_secs(), 0);
        assert_eq!(parsed.session_scope(), McpSessionScope::PerAgent);
        assert!(parsed.exclusive_keys.is_empty());
        assert!(parsed.validate("playwright").is_ok());

        let pooled_raw = json!({
            "transport": "stdio",
            "program": "/usr/local/bin/playwright-mcp",
            "idle_ttl_secs": 300,
            "session_scope": "shared",
            "exclusive_keys": ["chrome-profile:/tmp/profile-a"]
        });
        let pooled: McpInstallationConfigFile = serde_json::from_value(pooled_raw).unwrap();
        assert_eq!(pooled.idle_ttl_secs(), 300);
        assert_eq!(pooled.session_scope(), McpSessionScope::Shared);
        assert_eq!(pooled.exclusive_keys, vec!["chrome-profile:/tmp/profile-a"]);
        assert!(pooled.validate("playwright").is_ok());

        let mut bad = pooled.clone();
        bad.exclusive_keys = vec!["   ".into()];
        assert!(bad.validate("playwright").is_err());
        bad.exclusive_keys = vec!["line1\nline2".into()];
        assert!(bad.validate("playwright").is_err());
    }
}
