//! Declarative external harness profiles and their launch/session mapping.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::AcpError;
use crate::protocol::AuthMethod;

/// Sandbox policy requested for a harness launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    ReadOnly,
    WorkspaceWrite,
    /// No confinement is claimed by Holon; the harness runs with its own defaults.
    #[default]
    FullAccess,
}

/// Wire and permission contracts, independent of the configured executable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HarnessPolicy {
    #[default]
    SingleRoot,
    LegacyFlags,
    SandboxModeOption,
    DefaultApprovalOption,
}

impl AcpHarnessSpec {
    fn standard(
        name: &str,
        program: &str,
        policy: HarnessPolicy,
        env: &[&str],
        help: &str,
    ) -> Self {
        Self {
            policy,
            name: name.into(),
            program: program.into(),
            default_args: vec![],
            additional_dir_arg: None,
            sandbox_args: BTreeMap::new(),
            agent_arg: None,
            log_file_arg: None,
            disable_telemetry_arg: None,
            dangerously_skip_permissions_arg: None,
            session_option_keys: SessionOptionKeysMap::default(),
            env_allowlist: [
                "PATH",
                "HOME",
                "LANG",
                "LC_ALL",
                "TERM",
                "TMPDIR",
                "TMP",
                "TEMP",
                "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME",
                "XDG_DATA_HOME",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
            ]
            .into_iter()
            .chain(env.iter().copied())
            .map(str::to_owned)
            .collect(),
            api_key_env: vec![],
            auth_methods: vec![],
            auth_help: Some(help.into()),
            default_session_options: SessionOptions::default(),
        }
    }

    fn dsh() -> Self {
        let mut spec = Self::standard(
            "dsh",
            "dsh",
            HarnessPolicy::SingleRoot,
            &[],
            "configure the DeepSeek provider in the dsh acp profile",
        );
        spec.default_args = vec!["--profile".into(), "acp".into()];
        spec.api_key_env.push("DEEPSEEK_API_KEY".into());
        spec
    }

    fn codex() -> Self {
        let mut spec = Self::standard(
            "codex",
            "codex-acp",
            HarnessPolicy::SandboxModeOption,
            &["CODEX_PATH", "CODEX_HOME"],
            "sign in with `codex login` or configure a Codex API key",
        );
        let method = KnownAuthMethod::CodexApiKey;
        spec.auth_methods.push(method.id().into());
        spec.api_key_env = method
            .env_credentials()
            .iter()
            .map(|s| s.to_string())
            .collect();
        spec
    }

    fn claude_code() -> Self {
        let mut spec = Self::standard(
            "claude-code",
            "claude-agent-acp",
            HarnessPolicy::DefaultApprovalOption,
            &["CLAUDE_CODE_EXECUTABLE", "CLAUDE_CONFIG_DIR"],
            "sign in with Claude Code or configure an Anthropic API key",
        );
        spec.api_key_env = vec!["ANTHROPIC_API_KEY".into(), "CLAUDE_CODE_OAUTH_TOKEN".into()];
        spec
    }
}

impl SandboxMode {
    pub fn key(self) -> &'static str {
        match self {
            SandboxMode::ReadOnly => "read_only",
            SandboxMode::WorkspaceWrite => "workspace_write",
            SandboxMode::FullAccess => "full_access",
        }
    }
}

/// Session thinking level advertised by the Antigravity profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    Low,
    Medium,
    High,
    Extra,
    Max,
}

impl ThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            ThinkingLevel::Low => "Low",
            ThinkingLevel::Medium => "Medium",
            ThinkingLevel::High => "High",
            ThinkingLevel::Extra => "Extra",
            ThinkingLevel::Max => "Max",
        }
    }

    /// Parse a profile config value or ACP `thought_level` wire value
    /// (mapping both `extra` and `xhigh` to `ThinkingLevel::Extra`).
    pub fn parse_wire_or_config(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "extra" | "xhigh" => Some(Self::Extra),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

/// Session-scoped options a harness profile understands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    /// Execution mode label owned by the harness (for example a permission mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl SessionOptions {
    /// Render these options into a `session/new` `_meta` map.
    ///
    /// The key names are profile-declared values, not ACP wire contract; the
    /// profile owns them so a harness rename is a data change, not a code change.
    pub fn to_meta(&self) -> Map<String, Value> {
        self.to_meta_with(&SessionOptionKeys::default())
    }

    pub fn to_meta_with(&self, keys: &SessionOptionKeys) -> Map<String, Value> {
        let mut meta = Map::new();
        if let Some(model) = &self.model {
            meta.insert(keys.model.clone(), Value::String(model.clone()));
        }
        if let Some(level) = self.thinking_level {
            meta.insert(
                keys.thinking_level.clone(),
                Value::String(level.as_str().to_string()),
            );
        }
        if let Some(mode) = &self.mode {
            meta.insert(keys.mode.clone(), Value::String(mode.clone()));
        }
        meta
    }
}

/// Profile-declared `_meta` keys for session options.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOptionKeys {
    pub model: String,
    pub thinking_level: String,
    pub mode: String,
}

impl Default for SessionOptionKeys {
    fn default() -> Self {
        Self {
            model: "model".to_string(),
            thinking_level: "_meta.thinkingLevel".to_string(),
            mode: "_meta.mode".to_string(),
        }
    }
}

/// Inputs that shape a harness process launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchRequest {
    /// Bound execution root; the harness process `cwd`.
    pub workspace_dir: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    #[serde(default)]
    pub sandbox: SandboxMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    #[serde(default)]
    pub disable_telemetry: bool,
    /// Whether the launch may pass the profile's declared permission-bypass
    /// flag. Defaults to `false`; the runtime sets it from
    /// `acp.profiles.<name>.dangerously_skip_permissions`.
    #[serde(default)]
    pub dangerously_skip_permissions: bool,
}

/// Program and arguments for one harness launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl LaunchCommand {
    pub fn command_line(&self) -> String {
        let mut parts = vec![self.program.clone()];
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

/// Authentication methods this client recognizes by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownAuthMethod {
    OAuthPersonal,
    OAuthBusiness,
    GeminiApiKey,
    AgentPlatform,
    TerminalLogin,
    CodexApiKey,
}

impl KnownAuthMethod {
    pub const ALL: [KnownAuthMethod; 6] = [
        KnownAuthMethod::OAuthPersonal,
        KnownAuthMethod::OAuthBusiness,
        KnownAuthMethod::GeminiApiKey,
        KnownAuthMethod::AgentPlatform,
        KnownAuthMethod::TerminalLogin,
        KnownAuthMethod::CodexApiKey,
    ];

    pub fn id(self) -> &'static str {
        match self {
            KnownAuthMethod::OAuthPersonal => "oauth-personal",
            KnownAuthMethod::OAuthBusiness => "oauth-business",
            KnownAuthMethod::GeminiApiKey => "gemini-api-key",
            KnownAuthMethod::AgentPlatform => "agent-platform",
            KnownAuthMethod::TerminalLogin => "terminal-login",
            KnownAuthMethod::CodexApiKey => "api-key",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.id() == id)
    }

    /// Environment credentials that let a harness satisfy this method without
    /// an interactive login. Empty for methods that always need one.
    ///
    /// The harness activates the credential itself. This crate only checks
    /// that the variable reached the harness process and never reads its value.
    pub const fn env_credentials(self) -> &'static [&'static str] {
        match self {
            KnownAuthMethod::GeminiApiKey => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            KnownAuthMethod::CodexApiKey => &["CODEX_API_KEY", "OPENAI_API_KEY"],
            KnownAuthMethod::AgentPlatform => &[
                "GOOGLE_APPLICATION_CREDENTIALS",
                "GOOGLE_CLOUD_PROJECT",
                "GOOGLE_CLOUD_LOCATION",
                "AGY_ADC_AUTH",
            ],
            KnownAuthMethod::OAuthPersonal
            | KnownAuthMethod::OAuthBusiness
            | KnownAuthMethod::TerminalLogin => &[],
        }
    }
}

/// Declarative profile for one external ACP harness.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpHarnessSpec {
    #[serde(default)]
    pub policy: HarnessPolicy,
    pub name: String,
    pub program: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_dir_arg: Option<String>,
    /// Sandbox mode key -> arguments; absent key means "no flag for this mode".
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sandbox_args: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_arg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file_arg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_telemetry_arg: Option<String>,
    /// Flag that makes the harness auto-approve its own tool permission
    /// requests. Only passed when the launch request explicitly enables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangerously_skip_permissions_arg: Option<String>,
    pub session_option_keys: SessionOptionKeysMap,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_key_env: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_methods: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_help: Option<String>,
    #[serde(default)]
    pub default_session_options: SessionOptions,
}

/// Serializable form of [`SessionOptionKeys`] inside a profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOptionKeysMap {
    pub model: String,
    pub thinking_level: String,
    pub mode: String,
}

impl Default for SessionOptionKeysMap {
    fn default() -> Self {
        let keys = SessionOptionKeys::default();
        Self {
            model: keys.model,
            thinking_level: keys.thinking_level,
            mode: keys.mode,
        }
    }
}

impl From<&SessionOptionKeysMap> for SessionOptionKeys {
    fn from(map: &SessionOptionKeysMap) -> Self {
        Self {
            model: map.model.clone(),
            thinking_level: map.thinking_level.clone(),
            mode: map.mode.clone(),
        }
    }
}

impl AcpHarnessSpec {
    /// Build the process launch command for a request.
    pub fn build_launch(&self, request: &LaunchRequest) -> LaunchCommand {
        let mut args = self.default_args.clone();
        for directory in &request.additional_directories {
            if let Some(flag) = &self.additional_dir_arg {
                args.push(flag.clone());
                args.push(directory.clone());
            }
        }
        if let Some(flag) = &self.sandbox_args.get(request.sandbox.key()) {
            args.extend(flag.iter().cloned());
        }
        if let (Some(flag), Some(agent)) = (&self.agent_arg, &request.agent) {
            args.push(flag.clone());
            args.push(agent.clone());
        }
        if let (Some(flag), Some(log_file)) = (&self.log_file_arg, &request.log_file) {
            args.push(flag.clone());
            args.push(log_file.clone());
        }
        if request.disable_telemetry {
            if let Some(flag) = &self.disable_telemetry_arg {
                args.push(flag.clone());
            }
        }
        if request.dangerously_skip_permissions {
            if let Some(flag) = &self.dangerously_skip_permissions_arg {
                args.push(flag.clone());
            }
        }
        LaunchCommand {
            program: self.program.clone(),
            args,
        }
    }

    /// Keep only allowlisted environment variables plus declared API key vars.
    pub fn filter_env(&self, source: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        source
            .iter()
            .filter(|(name, _)| {
                self.env_allowlist.iter().any(|allowed| allowed == *name)
                    || self.api_key_env.iter().any(|allowed| allowed == *name)
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// Session `_meta` map for the profile's declared option keys.
    pub fn session_meta(&self, options: &SessionOptions) -> Map<String, Value> {
        if self.policy != HarnessPolicy::LegacyFlags {
            return Map::new();
        }
        options.to_meta_with(&SessionOptionKeys::from(&self.session_option_keys))
    }

    /// Authentication methods the peer advertised that this profile recognizes.
    pub fn known_auth_methods(&self, methods: &[AuthMethod]) -> Vec<KnownAuthMethod> {
        methods
            .iter()
            .filter(|method| self.auth_methods.contains(&method.id))
            .filter_map(|method| KnownAuthMethod::from_id(&method.id))
            .collect()
    }

    /// Structured `-32000` mapping for this profile.
    pub fn authentication_error(
        &self,
        message: impl Into<String>,
        methods: &[AuthMethod],
    ) -> AcpError {
        AcpError::AuthenticationRequired {
            message: message.into(),
            auth_methods: methods.iter().map(|method| method.id.clone()).collect(),
        }
    }
}

/// Registry of known harness profiles.
#[derive(Clone, Debug, Default)]
pub struct AcpHarnessRegistry {
    profiles: BTreeMap<String, AcpHarnessSpec>,
}

impl AcpHarnessRegistry {
    /// Only these built-ins may be selected by runtime configuration.
    pub fn with_builtin_profiles() -> Self {
        let mut registry = Self::default();
        registry.register(crate::antigravity::profile());
        registry.register(AcpHarnessSpec::dsh());
        registry.register(AcpHarnessSpec::codex());
        registry.register(AcpHarnessSpec::claude_code());
        registry
    }

    pub fn register(&mut self, spec: AcpHarnessSpec) -> Option<AcpHarnessSpec> {
        self.profiles.insert(spec.name.clone(), spec)
    }

    pub fn get(&self, name: &str) -> Option<&AcpHarnessSpec> {
        self.profiles.get(name)
    }

    pub fn require(&self, name: &str) -> Result<&AcpHarnessSpec, AcpError> {
        self.get(name).ok_or_else(|| AcpError::UnknownHarness {
            name: name.to_string(),
        })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.profiles.keys().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

#[cfg(test)]
mod tests;
