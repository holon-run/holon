//! Typed ACP wire v1 payloads.
//!
//! The shapes follow upstream ACP wire v1. Unknown fields are tolerated so a
//! newer harness does not break the client; unknown `session/update` variants
//! surface as [`SessionUpdate::Unknown`] while the raw notification payload is
//! retained by [`SessionNotification::raw`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// ACP wire version implemented by this client.
pub const ACP_PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs: Option<FsCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<SubagentCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<ElicitationCapabilities>,
}

impl ClientCapabilities {
    /// Default trimmed client capability set: `fs.*` and `terminal` are omitted.
    pub fn trimmed() -> Self {
        Self::default()
    }

    pub fn advertises_fs(&self) -> bool {
        self.fs.is_some()
    }

    pub fn advertises_terminal(&self) -> bool {
        self.terminal == Some(true)
    }

    pub fn with_terminal(mut self) -> Self {
        self.terminal = Some(true);
        self
    }

    pub fn with_plan_observation(mut self) -> Self {
        self.plan = Some(true);
        self
    }

    /// Advertise read-only observation of harness-internal child sessions.
    ///
    /// ACP wire v1 declares this capability by supplying an object, not a
    /// boolean. It grants no delegation, messaging, or mutation authority.
    pub fn with_subagent_observation(mut self) -> Self {
        self.subagents = Some(SubagentCapabilities::default());
        self
    }

    /// Advertise form elicitation support.
    ///
    /// Only call this when the parent execution can actually wait for an
    /// operator answer: advertising it obliges the client to answer
    /// `elicitation/create` instead of failing the request.
    pub fn with_elicitation_form(mut self) -> Self {
        self.elicitation = Some(ElicitationCapabilities {
            form: Some(ElicitationFormCapabilities::default()),
            url: None,
        });
        self
    }

    pub fn advertises_subagents(&self) -> bool {
        self.subagents.is_some()
    }

    pub fn advertises_elicitation_form(&self) -> bool {
        self.elicitation
            .as_ref()
            .and_then(|elicitation| elicitation.form.as_ref())
            .is_some()
    }
}

/// `subagents` client capability (ACP wire v1).
///
/// Supplying the object advertises child-session association and state
/// observation. The client never derives control authority from it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCapabilities {}

/// `elicitation` client capability (ACP wire v1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<ElicitationFormCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<ElicitationUrlCapabilities>,
}

/// Form elicitation support marker; supplying the object advertises support.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationFormCapabilities {}

/// URL elicitation support marker. Holon does not implement browser flows, so
/// it never advertises this capability.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationUrlCapabilities {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub client_capabilities: ClientCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_info: Option<ClientInfo>,
}

impl InitializeParams {
    pub fn new(client_capabilities: ClientCapabilities) -> Self {
        Self {
            protocol_version: ACP_PROTOCOL_VERSION,
            client_capabilities,
            client_info: None,
        }
    }

    pub fn with_client_info(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.client_info = Some(ClientInfo {
            name: name.into(),
            version: version.into(),
        });
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub embedded_context: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// `session/load` support, declared as `loadSession` by ACP wire v1.
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub prompt_capabilities: PromptCapabilities,
    /// Session lifecycle capabilities advertised by the agent.
    #[serde(default)]
    pub session_capabilities: SessionCapabilities,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

/// Capabilities carried by `agentCapabilities.sessionCapabilities`.
///
/// ACP wire v1 advertises each capability by presence: the field is absent (or
/// `null`) when unsupported, and an object such as `{}` when supported. Keeping
/// the raw value preserves that semantics and tolerates peers that send a
/// boolean instead of an object.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_directories: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

impl SessionCapabilities {
    /// Whether the agent advertises `session/resume`.
    pub fn supports_resume(&self) -> bool {
        declares(&self.resume)
    }

    /// Whether the agent advertises `session/list`.
    pub fn supports_list(&self) -> bool {
        declares(&self.list)
    }

    /// Whether the agent explicitly advertises append-mode `systemPrompt` support.
    ///
    /// Per RFC §3.3, bare `true` or `{}` without explicit append semantics is
    /// treated as unsupported so Holon never risks replacing the harness base
    /// system prompt.
    pub fn supports_system_prompt_append(&self) -> bool {
        match &self.system_prompt {
            Some(Value::Object(obj)) => {
                if obj.get("append").and_then(Value::as_bool) == Some(false)
                    || obj.get("mode").and_then(Value::as_str) == Some("replace")
                {
                    return false;
                }
                obj.get("append").and_then(Value::as_bool) == Some(true)
                    || obj.get("mode").and_then(Value::as_str) == Some("append")
            }
            _ => false,
        }
    }
}

/// ACP v1 presence semantics: an object declaration (typically `{}`) or `true`
/// means supported; absent, `null`, or `false` means unsupported.
fn declares(capability: &Option<Value>) -> bool {
    match capability {
        Some(Value::Bool(flag)) => *flag,
        None | Some(Value::Null) => false,
        Some(_) => true,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl AuthMethod {
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            description: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    #[serde(default)]
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_capabilities: AgentCapabilities,
    #[serde(default)]
    pub auth_methods: Vec<AuthMethod>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

impl InitializeResult {
    /// Whether the peer declared `session/resume` support.
    pub fn supports_resume(&self) -> bool {
        self.agent_capabilities
            .session_capabilities
            .supports_resume()
    }

    /// Whether the peer declared `session/load` support.
    pub fn supports_load(&self) -> bool {
        self.agent_capabilities.load_session
    }
}

/// `authenticate` request: the peer activates one method it advertised in the
/// `initialize` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateRequest {
    pub method_id: String,
}

impl AuthenticateRequest {
    pub fn new(method_id: impl Into<String>) -> Self {
        Self {
            method_id: method_id.into(),
        }
    }
}

/// `authenticate` result. A peer that still requires authentication answers
/// `authenticated: false` with the methods that remain.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateResponse {
    /// Absent on peers that only acknowledge; the request repeated by the
    /// caller is what proves the method was activated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authenticated: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<AuthMethod>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNewParams {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl SessionNewParams {
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            ..Self::default()
        }
    }

    pub fn with_additional_directories(mut self, directories: Vec<String>) -> Self {
        self.additional_directories = directories;
        self
    }

    pub fn with_meta(mut self, meta: Map<String, Value>) -> Self {
        self.meta = Some(meta);
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumeParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl SessionResumeParams {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoadParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl SessionLoadParams {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub session_id: String,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModelChoice {
    pub id: String,
    pub name: String,
}

impl SessionInfo {
    /// Apply a full replacement advertisement from this logical session.
    pub fn apply_config_options(&mut self, options: Vec<Value>) {
        self.extra
            .insert("configOptions".into(), Value::Array(options));
        // A superseded legacy advertisement is no longer evidence of a current
        // model or available choices after a modern configuration update.
        self.extra.remove("models");
    }

    /// The harness's advertised selection, never an inference from request metadata.
    pub fn current_model_id(&self) -> Option<&str> {
        model_config_option(&self.extra)
            .and_then(|option| option.get("currentValue")?.as_str())
            .or_else(|| self.extra.get("models")?.get("currentModelId")?.as_str())
            .filter(|id| !id.is_empty())
    }

    pub(crate) fn model_config_id(&self) -> Option<&str> {
        model_config_option(&self.extra)?.get("id")?.as_str()
    }

    /// True when the harness explicitly included a `configOptions` array
    /// (including an empty or model-free replacement from `ConfigOptionUpdate`)
    /// or a legacy `models.availableModels` array.
    pub fn has_model_advertisement(&self) -> bool {
        self.extra.get("configOptions").is_some_and(Value::is_array)
            || self
                .extra
                .get("models")
                .and_then(|state| state.get("availableModels"))
                .is_some_and(Value::is_array)
    }

    pub fn model_choices(&self) -> Vec<SessionModelChoice> {
        fn push(choices: &mut Vec<SessionModelChoice>, value: &Value, id_key: &str) {
            let Some(id) = value
                .get(id_key)
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                return;
            };
            if !choices.iter().any(|choice| choice.id == id) {
                choices.push(SessionModelChoice {
                    id: id.to_owned(),
                    name: value
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(id)
                        .to_owned(),
                });
            }
        }

        let mut choices = Vec::new();
        if let Some(config) = model_config_option(&self.extra) {
            if let Some(options) = config.get("options").and_then(Value::as_array) {
                for option in options {
                    if let Some(group) = option.get("options").and_then(Value::as_array) {
                        for item in group {
                            push(&mut choices, item, "value");
                        }
                    } else {
                        push(&mut choices, option, "value");
                    }
                }
            }
        } else if let Some(models) = self
            .extra
            .get("models")
            .and_then(|state| state.get("availableModels"))
            .and_then(Value::as_array)
        {
            for model in models {
                push(&mut choices, model, "modelId");
            }
        }
        choices
    }

    pub(crate) fn forget_current_model(&mut self) {
        if let Some(options) = self
            .extra
            .get_mut("configOptions")
            .and_then(Value::as_array_mut)
        {
            for option in options {
                if option.get("category").and_then(Value::as_str) == Some("model") {
                    if let Some(option) = option.as_object_mut() {
                        option.remove("currentValue");
                    }
                }
            }
        }
        if let Some(models) = self.extra.get_mut("models").and_then(Value::as_object_mut) {
            models.remove("currentModelId");
        }
    }

    pub(crate) fn apply_legacy_model_state(&mut self, value: &Value) {
        let state = value.get("models").unwrap_or(value);
        for field in ["currentModelId", "availableModels"] {
            if let Some(value) = state.get(field) {
                let models = self
                    .extra
                    .entry("models")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(models) = models.as_object_mut() {
                    models.insert(field.into(), value.clone());
                }
            }
        }
    }
}

pub(crate) fn model_config_option(extra: &Map<String, Value>) -> Option<&Value> {
    extra
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|option| {
            option.get("category").and_then(Value::as_str) == Some("model")
                && option.get("type").and_then(Value::as_str) == Some("select")
        })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(default)]
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: String,
    },
    ResourceLink {
        #[serde(default)]
        uri: String,
        #[serde(default)]
        name: Option<String>,
    },
    /// Variant this client version does not model.
    #[serde(other)]
    Unknown,
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentBlock::Text { text } => Some(text),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
}

impl PromptParams {
    pub fn text(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            prompt: vec![ContentBlock::text(text)],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptResult {
    #[serde(rename = "stopReason")]
    pub stop_reason: StopReason,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<ToolCallStatus>,
    #[serde(default)]
    pub content: Option<Value>,
    #[serde(default)]
    pub locations: Option<Value>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub raw_output: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    #[serde(default)]
    pub tool_call_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<ToolCallStatus>,
    #[serde(default)]
    pub content: Option<Value>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub raw_output: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

/// One `subagent_update` patch (ACP wire v1).
///
/// The update announces a child session owned by the enclosing session, or
/// patches its display metadata and work state. Omitted fields keep their
/// previous value; `null` clears them. This is read-only progress evidence and
/// never establishes Holon supervision or control authority.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpdate {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommand {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input: Option<Value>,
}

/// Cumulative session cost reported on a `usage_update`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCost {
    #[serde(default)]
    pub amount: f64,
    #[serde(default)]
    pub currency: String,
}

/// One projected `session/update` variant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum SessionUpdate {
    #[serde(rename_all = "camelCase")]
    AgentMessageChunk { content: ContentBlock },
    #[serde(rename_all = "camelCase")]
    AgentThoughtChunk { content: ContentBlock },
    #[serde(rename_all = "camelCase")]
    ToolCall { tool_call: ToolCall },
    #[serde(rename_all = "camelCase")]
    ToolCallUpdate { tool_call_update: ToolCallUpdate },
    #[serde(rename_all = "camelCase")]
    Plan { entries: Vec<PlanEntry> },
    #[serde(rename_all = "camelCase")]
    UsageUpdate {
        #[serde(default)]
        used: u64,
        #[serde(default)]
        size: u64,
        /// Cumulative session cost; absent when the agent does not report it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<UsageCost>,
    },
    #[serde(rename_all = "camelCase")]
    CurrentModeUpdate {
        #[serde(default)]
        current_mode_id: String,
    },
    #[serde(rename_all = "camelCase")]
    ConfigOptionUpdate { config_options: Vec<Value> },
    #[serde(rename_all = "camelCase")]
    AvailableCommandsUpdate {
        #[serde(default)]
        available_commands: Vec<AvailableCommand>,
    },
    /// Read-only announcement or metadata patch for a child session.
    #[serde(rename_all = "camelCase")]
    SubagentUpdate {
        #[serde(default)]
        session_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        state: Option<Value>,
    },
    /// Variant this client version does not model; raw payload stays on the notification.
    #[serde(other)]
    Unknown,
}

impl SessionUpdate {
    pub fn kind(&self) -> &'static str {
        match self {
            SessionUpdate::AgentMessageChunk { .. } => "agent_message_chunk",
            SessionUpdate::AgentThoughtChunk { .. } => "agent_thought_chunk",
            SessionUpdate::ToolCall { .. } => "tool_call",
            SessionUpdate::ToolCallUpdate { .. } => "tool_call_update",
            SessionUpdate::Plan { .. } => "plan",
            SessionUpdate::UsageUpdate { .. } => "usage_update",
            SessionUpdate::CurrentModeUpdate { .. } => "current_mode_update",
            SessionUpdate::ConfigOptionUpdate { .. } => "config_option_update",
            SessionUpdate::AvailableCommandsUpdate { .. } => "available_commands_update",
            SessionUpdate::SubagentUpdate { .. } => "subagent_update",
            SessionUpdate::Unknown => "unknown",
        }
    }
}

/// One `session/update` notification with its session id and raw payload.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionNotification {
    pub session_id: String,
    pub update: SessionUpdate,
    pub raw: Value,
}

impl SessionNotification {
    /// Parse notification params; returns `None` when the payload is not a
    /// `session/update` notification.
    pub fn from_params(params: Option<&Value>) -> Result<Option<Self>, crate::error::AcpError> {
        let Some(params) = params else {
            return Ok(None);
        };
        let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
            return Ok(None);
        };
        let Some(update_value) = params.get("update") else {
            return Ok(None);
        };
        // ACP sends tool fields beside the discriminator. Normalize them at
        // ingress without changing the existing nested callback variants or raw evidence.
        let mut payload = update_value.clone();
        if let Some(fields) = payload.as_object_mut() {
            let wrapper = match fields.get("sessionUpdate").and_then(Value::as_str) {
                Some("tool_call") => Some("toolCall"),
                Some("tool_call_update") => Some("toolCallUpdate"),
                _ => None,
            };
            if let Some(wrapper) = wrapper
                .filter(|key| fields.contains_key("toolCallId") && !fields.contains_key(*key))
            {
                let tag = fields
                    .remove("sessionUpdate")
                    .expect("matched discriminator");
                let tool = std::mem::take(fields);
                fields.insert("sessionUpdate".into(), tag);
                fields.insert(wrapper.into(), Value::Object(tool));
            }
        }
        let update: SessionUpdate = serde_json::from_value(payload).map_err(|error| {
            crate::error::AcpError::protocol(format!("invalid session/update payload: {error}"))
        })?;
        Ok(Some(Self {
            session_id: session_id.to_string(),
            update,
            raw: update_value.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trimmed_capabilities_omit_fs_and_terminal() {
        let value = serde_json::to_value(ClientCapabilities::trimmed()).unwrap();
        assert_eq!(value, json!({}));
        let capabilities = ClientCapabilities::trimmed();
        assert!(!capabilities.advertises_fs());
        assert!(!capabilities.advertises_terminal());
    }

    #[test]
    fn explicit_capabilities_are_serialized() {
        let mut capabilities = ClientCapabilities::trimmed().with_terminal();
        capabilities.fs = Some(FsCapabilities {
            read_text_file: true,
            write_text_file: false,
        });
        let value = serde_json::to_value(capabilities).unwrap();
        assert_eq!(
            value,
            json!({
                "terminal": true,
                "fs": {"readTextFile": true, "writeTextFile": false},
            })
        );
    }

    #[test]
    fn optional_observation_capabilities_use_wire_object_markers() {
        let capabilities = ClientCapabilities::trimmed()
            .with_plan_observation()
            .with_subagent_observation()
            .with_elicitation_form();
        assert!(capabilities.advertises_subagents());
        assert!(capabilities.advertises_elicitation_form());
        assert_eq!(
            serde_json::to_value(capabilities).unwrap(),
            json!({
                "plan": true,
                "subagents": {},
                "elicitation": {"form": {}},
            })
        );
    }

    #[test]
    fn parses_subagent_update_without_granting_supervision() {
        let notification = SessionNotification::from_params(Some(&json!({
            "sessionId": "parent",
            "update": {
                "sessionUpdate": "subagent_update",
                "sessionId": "child-1",
                "title": "Research",
                "description": "Read-only child",
                "state": {"status": "working"},
            },
        })))
        .unwrap()
        .expect("subagent notification");
        let SessionUpdate::SubagentUpdate {
            session_id,
            title,
            state,
            ..
        } = notification.update
        else {
            panic!("expected subagent update");
        };
        assert_eq!(session_id, "child-1");
        assert_eq!(title.as_deref(), Some("Research"));
        assert_eq!(state, Some(json!({"status": "working"})));
    }

    #[test]
    fn initialize_result_reads_session_capabilities_from_agent_capabilities() {
        let result: InitializeResult = serde_json::from_value(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {"resume": {}, "list": {}},
            },
            "authMethods": [{"id": "oauth-personal", "name": "Personal OAuth"}],
        }))
        .unwrap();
        assert!(result.supports_resume());
        assert!(result.supports_load());
        assert!(result
            .agent_capabilities
            .session_capabilities
            .supports_list());
        assert_eq!(result.auth_methods[0].id, "oauth-personal");
    }

    #[test]
    fn absent_or_null_session_capabilities_mean_unsupported() {
        let result: InitializeResult = serde_json::from_value(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": false,
                "sessionCapabilities": {"resume": null},
            },
        }))
        .unwrap();
        assert!(!result.supports_resume());
        assert!(!result.supports_load());
    }

    #[test]
    fn legacy_top_level_session_capabilities_never_grant_support() {
        // A top-level block is not part of ACP wire v1: tolerate it, but never
        // read resume/load support from it.
        let result: InitializeResult = serde_json::from_value(json!({
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": false},
            "sessionCapabilities": {"resume": true, "load": true},
        }))
        .unwrap();
        assert!(!result.supports_resume());
        assert!(!result.supports_load());
        assert_eq!(result.extra["sessionCapabilities"]["resume"], json!(true));
    }

    #[test]
    fn projects_known_and_unknown_session_updates() {
        let params = json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking"}},
        });
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        assert_eq!(notification.session_id, "s1");
        assert!(matches!(
            notification.update,
            SessionUpdate::AgentThoughtChunk { .. }
        ));

        let params = json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "future_variant", "payload": {"x": 1}},
        });
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        assert_eq!(notification.update, SessionUpdate::Unknown);
        assert_eq!(notification.raw["payload"], json!({"x": 1}));
    }

    #[test]
    fn maps_flat_tool_updates_without_rewriting_raw_evidence() {
        let start = json!({
            "sessionUpdate": "tool_call", "toolCallId": "t1", "kind": "execute",
            "status": "in_progress", "rawInput": {"secret": "input"}
        });
        let end = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed", "rawOutput": {"secret": "output"}
        });
        let parse = |raw: &Value| {
            let params = json!({"sessionId": "s1", "update": raw});
            let notification = SessionNotification::from_params(Some(&params))
                .unwrap()
                .unwrap();
            assert_eq!(&notification.raw, raw);
            notification.update
        };
        assert!(
            matches!(parse(&start), SessionUpdate::ToolCall { tool_call }
            if tool_call.tool_call_id == "t1" && tool_call.kind.as_deref() == Some("execute")
                && tool_call.status == Some(ToolCallStatus::InProgress)
                && tool_call.raw_input == Some(json!({"secret": "input"})))
        );
        assert!(
            matches!(parse(&end), SessionUpdate::ToolCallUpdate { tool_call_update }
            if tool_call_update.tool_call_id == "t1"
                && tool_call_update.status == Some(ToolCallStatus::Completed)
                && tool_call_update.raw_output == Some(json!({"secret": "output"})))
        );
    }

    #[test]
    fn maps_tool_call_and_usage_updates() {
        let params = json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "tool_call", "toolCall": {"toolCallId": "t1", "status": "in_progress"}},
        });
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        match notification.update {
            SessionUpdate::ToolCall { tool_call } => {
                assert_eq!(tool_call.tool_call_id, "t1");
                assert_eq!(tool_call.status, Some(ToolCallStatus::InProgress));
            }
            other => panic!("unexpected update: {other:?}"),
        }

        let params = json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "usage_update", "used": 10, "size": 100},
        });
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        assert_eq!(
            notification.update,
            SessionUpdate::UsageUpdate {
                used: 10,
                size: 100,
                cost: None,
            }
        );

        let params = json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "usage_update",
                "used": 10,
                "size": 100,
                "cost": {"amount": 0.25, "currency": "USD"},
            },
        });
        let notification = SessionNotification::from_params(Some(&params))
            .unwrap()
            .unwrap();
        assert_eq!(
            notification.update,
            SessionUpdate::UsageUpdate {
                used: 10,
                size: 100,
                cost: Some(UsageCost {
                    amount: 0.25,
                    currency: "USD".to_string(),
                }),
            }
        );
    }

    #[test]
    fn parses_prompt_result_stop_reason() {
        let result: PromptResult =
            serde_json::from_value(json!({"stopReason": "cancelled"})).unwrap();
        assert_eq!(result.stop_reason, StopReason::Cancelled);
        let unknown: PromptResult =
            serde_json::from_value(json!({"stopReason": "future"})).unwrap();
        assert_eq!(unknown.stop_reason, StopReason::Unknown);
    }

    #[test]
    fn system_prompt_capability_requires_explicit_append_semantics() {
        let caps_with = |val: Option<Value>| SessionCapabilities {
            system_prompt: val,
            ..Default::default()
        };
        assert!(!caps_with(None).supports_system_prompt_append());
        assert!(!caps_with(Some(Value::Null)).supports_system_prompt_append());
        assert!(!caps_with(Some(json!(false))).supports_system_prompt_append());
        assert!(!caps_with(Some(json!(true))).supports_system_prompt_append());
        assert!(!caps_with(Some(json!({}))).supports_system_prompt_append());
        assert!(!caps_with(Some(json!({"append": false}))).supports_system_prompt_append());
        assert!(!caps_with(Some(json!({"mode": "replace"}))).supports_system_prompt_append());
        assert!(!caps_with(Some(json!({"append": false, "mode": "append"})))
            .supports_system_prompt_append());
        assert!(caps_with(Some(json!({"append": true}))).supports_system_prompt_append());
        assert!(caps_with(Some(json!({"mode": "append"}))).supports_system_prompt_append());
    }
}
