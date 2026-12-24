//! ACP turn driver: supervise one delegated turn inside an external harness.
//!
//! The driver owns the inner loop of a delegated turn. It spawns the harness
//! process through `ProcessHost`, negotiates the ACP handshake, drives one
//! `session/prompt`, projects `session/update` evidence into the append-only
//! ledger, and settles the turn with the harness' final message.
//!
//! The harness owns model selection, its own tool definitions, and its own
//! context handling. Holon never dispatches harness tool calls locally and
//! never claims a confinement the harness does not provide.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use holon_acp::harness::{AcpHarnessSpec, LaunchRequest, SandboxMode};
use holon_acp::protocol::{
    ClientCapabilities, ContentBlock, InitializeParams, PromptParams, SessionLoadParams,
    SessionNewParams, SessionResumeParams, SessionUpdate, StopReason, ToolCall, ToolCallStatus,
    ToolCallUpdate,
};
use holon_acp::{
    AcpClient, AcpClientHandler, AcpError, CancelHandle, ElicitationRequest, ElicitationResponse,
    PermissionOutcome, PermissionRequest,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::provider::{ModelBlock, ProviderBlockData};
use crate::system::process::{
    RegisteredProcessGroupProbe, RegisteredProcessGroupQuiescence, RunningProcess,
};
use crate::system::{
    CaptureSpec, EffectiveExecution, ProcessEnvPolicy, ProcessHost, ProcessPurpose, ProcessRequest,
    ProgramInvocation, StdioSpec, StopSignal,
};
use crate::types::{AuthorityClass, ToolExecutionRecord, ToolExecutionStatus, TranscriptEntry};

/// Provider-data format marker for every ACP-projected block.
pub(crate) const ACP_PROVIDER_DATA_FORMAT: &str = "acp_v1";

/// How long a cancelled turn may take to settle before the process is stopped.
const CANCEL_SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a graceful stop may take before the process group is forced.
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for the process group to report itself empty.
const PROCESS_GROUP_QUIESCENCE_TIMEOUT: Duration = Duration::from_secs(5);
const ACP_STDERR_TAIL_MAX_BYTES: usize = 16 * 1024;
const ACP_STDERR_SETTLE_TIMEOUT: Duration = Duration::from_millis(100);

/// Bounded ring buffer retaining the trailing bytes written to a harness process's stderr.
#[derive(Clone, Default)]
struct BoundedStderrTail {
    bytes: Arc<std::sync::Mutex<std::collections::VecDeque<u8>>>,
    eof: Arc<std::sync::atomic::AtomicBool>,
    eof_notify: Arc<tokio::sync::Notify>,
}

impl BoundedStderrTail {
    fn push(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut buf = self.bytes.lock().unwrap_or_else(|err| err.into_inner());
        if chunk.len() >= ACP_STDERR_TAIL_MAX_BYTES {
            buf.clear();
            buf.extend(&chunk[chunk.len() - ACP_STDERR_TAIL_MAX_BYTES..]);
            return;
        }
        let total = buf.len() + chunk.len();
        if total > ACP_STDERR_TAIL_MAX_BYTES {
            buf.drain(..(total - ACP_STDERR_TAIL_MAX_BYTES));
        }
        buf.extend(chunk);
    }

    fn mark_eof(&self) {
        self.eof.store(true, std::sync::atomic::Ordering::Release);
        self.eof_notify.notify_waiters();
    }

    fn snapshot(&self) -> Option<String> {
        let buf = self.bytes.lock().unwrap_or_else(|err| err.into_inner());
        if buf.is_empty() {
            return None;
        }
        let bytes: Vec<u8> = buf.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    async fn snapshot_settled(&self) -> Option<String> {
        if !self.eof.load(std::sync::atomic::Ordering::Acquire) {
            let notified = self.eof_notify.notified();
            if !self.eof.load(std::sync::atomic::Ordering::Acquire) {
                let _ = tokio::time::timeout(ACP_STDERR_SETTLE_TIMEOUT, notified).await;
            }
        }
        self.snapshot()
    }
}

/// Harness binding resolved for one ACP-driven agent.
#[derive(Debug, Clone)]
pub(crate) struct AcpDriverBinding {
    /// Harness profile name; resolves to a built-in or configured profile.
    pub profile: String,
    /// Role text delivered through the negotiated persona channel.
    pub role: Option<String>,
}

/// One decision taken by the static permission gate.
#[derive(Debug, Clone)]
pub(crate) struct AcpPermissionDecision {
    pub outcome: &'static str,
    pub reason: String,
    pub tool_call_id: Option<String>,
    pub kind: Option<String>,
    pub path: Option<String>,
}

impl AcpPermissionDecision {
    fn to_value(&self) -> Value {
        json!({
            "outcome": self.outcome,
            "reason": self.reason,
            "tool_call_id": self.tool_call_id,
            "kind": self.kind,
            "path": self.path,
        })
    }
}

/// How the driver treats permission and elicitation prompts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcpPermissionMode {
    /// Never wait for an operator; apply the static gate and its fallbacks.
    Unattended,
    /// Surface the request through the control plane and wait, bounded by the
    /// configured interaction timeout.
    Interactive,
}

impl AcpPermissionMode {
    fn parse(value: Option<&str>) -> Result<Self> {
        match value.unwrap_or("unattended") {
            "unattended" => Ok(Self::Unattended),
            "interactive" => Ok(Self::Interactive),
            other => Err(anyhow!(
                "unknown ACP permission mode `{other}`; expected `unattended` or `interactive`"
            )),
        }
    }

    fn is_interactive(self) -> bool {
        self == Self::Interactive
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Unattended => "unattended",
            Self::Interactive => "interactive",
        }
    }
}

/// A decision an operator can return for a pending permission request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcpPermissionDecisionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

/// What the gate is waiting for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AcpInteractionRequest {
    Permission {
        tool_call: Value,
        options: Vec<holon_acp::PermissionOption>,
        scope: AcpGrantScope,
    },
    Elicitation {
        message: String,
        requested_schema: Option<Value>,
        tool_call_id: Option<String>,
    },
}

impl AcpInteractionRequest {
    fn kind(&self) -> &'static str {
        match self {
            Self::Permission { .. } => "permission",
            Self::Elicitation { .. } => "elicitation",
        }
    }
}

/// The operator answer that resolves a pending interaction.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AcpInteractionResolution {
    Permission(AcpPermissionDecisionKind),
    Elicitation(ElicitationResponse),
}

/// Parse an operator-supplied interaction resolution body.
pub(crate) fn parse_interaction_resolution(body: &Value) -> Result<AcpInteractionResolution> {
    if let Some(decision) = body.get("decision").and_then(Value::as_str) {
        let decision = match decision {
            "allow_once" => AcpPermissionDecisionKind::AllowOnce,
            "allow_always" => AcpPermissionDecisionKind::AllowAlways,
            "reject_once" => AcpPermissionDecisionKind::RejectOnce,
            "reject_always" => AcpPermissionDecisionKind::RejectAlways,
            other => {
                return Err(anyhow!(
                    "unknown permission decision `{other}`; expected allow_once, allow_always, reject_once, or reject_always"
                ));
            }
        };
        return Ok(AcpInteractionResolution::Permission(decision));
    }
    if let Some(action) = body.get("action").and_then(Value::as_str) {
        let response = match action {
            "accept" => ElicitationResponse::Accept {
                content: body
                    .get("content")
                    .cloned()
                    .filter(|content| !content.is_null()),
            },
            "decline" => ElicitationResponse::Decline,
            "cancel" => ElicitationResponse::Cancel,
            other => {
                return Err(anyhow!(
                    "unknown elicitation action `{other}`; expected accept, decline, or cancel"
                ));
            }
        };
        return Ok(AcpInteractionResolution::Elicitation(response));
    }
    Err(anyhow!(
        "interaction resolution requires `decision` or `action`"
    ))
}

/// One pending interaction and the channel that delivers its answer.
#[derive(Debug)]
pub(crate) struct PendingAcpInteraction {
    pub(crate) id: String,
    pub(crate) agent_id: String,
    pub(crate) session_id: String,
    pub(crate) created_at: chrono::DateTime<chrono::Utc>,
    pub(crate) request: AcpInteractionRequest,
    pub(crate) responder: tokio::sync::oneshot::Sender<AcpInteractionResolution>,
    roster_prompt: Option<crate::host::roster_attention::RosterPromptGuard>,
}

impl PendingAcpInteraction {
    /// Operator-facing view. Never carries the response channel.
    pub(crate) fn to_value(&self) -> Value {
        let mut value = json!({
            "interaction_id": self.id,
            "agent_id": self.agent_id,
            "session_id": self.session_id,
            "kind": self.request.kind(),
            "created_at": self.created_at,
        });
        if let AcpInteractionRequest::Permission {
            tool_call,
            options,
            scope,
        } = &self.request
        {
            value["tool_call"] = tool_call.clone();
            value["options"] = serde_json::to_value(options).unwrap_or(Value::Null);
            value["scope"] = scope.to_value();
        }
        if let AcpInteractionRequest::Elicitation {
            message,
            requested_schema,
            tool_call_id,
        } = &self.request
        {
            value["message"] = json!(message);
            value["requested_schema"] = requested_schema.clone().unwrap_or(Value::Null);
            value["tool_call_id"] = json!(tool_call_id);
        }
        value
    }
}

/// Why a pending interaction left the registry without operator input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcpSettledReason {
    /// An operator answered it.
    Resolved,
    /// The bounded wait elapsed before an answer arrived.
    TimedOut,
    /// The asking turn was cancelled or its future was dropped.
    Cancelled,
}

impl AcpSettledReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A recently settled interaction, retained briefly so a late operator answer
/// can be explained instead of reported as nonexistent.
#[derive(Clone, Debug)]
pub(crate) struct AcpSettledInteraction {
    pub(crate) reason: AcpSettledReason,
    pub(crate) settled_at: chrono::DateTime<chrono::Utc>,
}

/// How a resolution attempt ended, so the control plane can distinguish a
/// settled interaction from one that never existed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpInteractionOutcome {
    /// The pending interaction existed and was answered.
    Resolved,
    /// The interaction already settled (resolved, timed out, or cancelled).
    AlreadySettled(&'static str),
    /// No such interaction was ever registered, or it aged out of the registry.
    Unknown,
}

/// How long a settled interaction stays available to explain a late answer.
const ACP_SETTLED_TTL: Duration = Duration::from_secs(600);
/// Upper bound on retained settled interactions per runtime.
const ACP_SETTLED_CAP: usize = 128;

fn insert_settled_interaction(
    settled: &mut BTreeMap<String, AcpSettledInteraction>,
    id: String,
    reason: AcpSettledReason,
) {
    let now = chrono::Utc::now();
    let cutoff = now
        - chrono::Duration::from_std(ACP_SETTLED_TTL)
            .unwrap_or_else(|_| chrono::Duration::seconds(600));
    settled.retain(|_, entry| entry.settled_at >= cutoff);
    settled.insert(
        id,
        AcpSettledInteraction {
            reason,
            settled_at: now,
        },
    );
    while settled.len() > ACP_SETTLED_CAP {
        let oldest = settled
            .iter()
            .min_by_key(|(_, entry)| entry.settled_at)
            .map(|(key, _)| key.clone());
        match oldest {
            Some(key) => {
                settled.remove(&key);
            }
            None => break,
        }
    }
}

/// Scope key for one `allow_always` grant.
///
/// The key is deliberately conservative: the same normalized tool kind and the
/// exact set of claimed paths must repeat inside the same session and trust
/// domain. A request without a path claim never widens a path grant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AcpGrantScope {
    pub(crate) tool_kind: Option<String>,
    pub(crate) path_scope: Option<String>,
}

impl AcpGrantScope {
    fn to_value(&self) -> Value {
        json!({
            "tool_kind": self.tool_kind,
            "path_scope": self.path_scope,
        })
    }

    fn matches_grant(&self, grant: &crate::types::AcpSessionGrant, trust_domain: &str) -> bool {
        grant.trust_domain == trust_domain
            && grant.tool_kind == self.tool_kind
            && grant.path_scope == self.path_scope
    }

    fn to_grant(&self, trust_domain: &str) -> crate::types::AcpSessionGrant {
        crate::types::AcpSessionGrant {
            tool_kind: self.tool_kind.clone(),
            path_scope: self.path_scope.clone(),
            trust_domain: trust_domain.to_string(),
        }
    }
}

/// Static gate for `session/request_permission`.
///
/// The gate never asks a human: an unattended turn must not hang on a prompt
/// the operator cannot see. Every decision is recorded with its reason.
struct AcpPermissionGate {
    roots: Vec<PathBuf>,
    access: crate::system::WorkspaceEffectiveAccess,
    writable: bool,
    process_execution_exposed: bool,
    mode: AcpPermissionMode,
    trust_domain: String,
    grants: Mutex<Vec<crate::types::AcpSessionGrant>>,
    decisions: Mutex<Vec<AcpPermissionDecision>>,
    interaction: Option<Arc<dyn AcpInteractionChannel>>,
}

impl AcpPermissionGate {
    fn new(
        execution: &EffectiveExecution,
        mode: AcpPermissionMode,
        interaction: Option<Arc<dyn AcpInteractionChannel>>,
    ) -> Self {
        Self::with_effective_access(
            execution,
            execution.workspace.effective_access(),
            mode,
            interaction,
        )
    }

    fn with_effective_access(
        execution: &EffectiveExecution,
        access: crate::system::WorkspaceEffectiveAccess,
        mode: AcpPermissionMode,
        interaction: Option<Arc<dyn AcpInteractionChannel>>,
    ) -> Self {
        let mut roots = vec![execution.workspace.execution_root().to_path_buf()];
        roots.extend(
            execution
                .attached_workspaces
                .iter()
                .map(|(_, path)| path.clone()),
        );
        let trust_domain = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            roots,
            access,
            writable: access.allows_write(),
            process_execution_exposed: execution.profile.process_execution_exposed,
            mode,
            trust_domain,
            grants: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            interaction,
        }
    }

    /// Load persisted session grants. Only the same logical session may carry
    /// them: a rebuilt or newly created session starts with an empty set.
    fn load_grants(&self, grants: &[crate::types::AcpSessionGrant]) {
        if let Ok(mut current) = self.grants.lock() {
            *current = grants.to_vec();
        }
    }

    fn grants(&self) -> Vec<crate::types::AcpSessionGrant> {
        self.grants
            .lock()
            .map(|grants| grants.clone())
            .unwrap_or_default()
    }

    fn record(&self, decision: AcpPermissionDecision) {
        if let Ok(mut decisions) = self.decisions.lock() {
            decisions.push(decision);
        }
    }

    fn recorded(&self) -> Vec<Value> {
        self.decisions
            .lock()
            .map(|decisions| {
                decisions
                    .iter()
                    .map(AcpPermissionDecision::to_value)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Take the decisions recorded so far, leaving the gate empty.
    ///
    /// A resident gate outlives a single turn, so each turn must consume only
    /// its own decisions instead of re-reporting earlier ones.
    fn drain(&self) -> Vec<Value> {
        self.decisions
            .lock()
            .map(|mut decisions| {
                decisions
                    .drain(..)
                    .map(|decision| decision.to_value())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Decide one request against the bound execution scope.
    ///
    /// Policy rejection always wins. Only a request that passes policy may be
    /// answered by a cached session grant or by an operator decision.
    async fn decide(&self, request: &PermissionRequest) -> PermissionOutcome {
        let tool_call_id = string_field(&request.tool_call, "toolCallId");
        let kind = string_field(&request.tool_call, "kind");
        let title = string_field(&request.tool_call, "title");
        let outside = candidate_paths(&request.tool_call)
            .into_iter()
            .find(|path| !self.path_is_bound(path));
        if let Some(path) = outside {
            return self.reject(
                request,
                AcpPermissionDecision {
                    outcome: "reject",
                    reason: "path_outside_bound_execution_root".to_string(),
                    tool_call_id,
                    kind,
                    path: Some(path),
                },
            );
        }

        if !self.access.allows_read() {
            return self.reject(
                request,
                AcpPermissionDecision {
                    outcome: "reject",
                    reason: "bound_workspace_unauthorized".to_string(),
                    tool_call_id,
                    kind,
                    path: None,
                },
            );
        }

        if !self.writable && (is_write_kind(kind.as_deref()) || is_write_kind(title.as_deref())) {
            return self.reject(
                request,
                AcpPermissionDecision {
                    outcome: "reject",
                    reason: "bound_workspace_is_read_only".to_string(),
                    tool_call_id,
                    kind,
                    path: None,
                },
            );
        }

        if !self.process_execution_exposed
            && (is_process_kind(kind.as_deref()) || is_process_kind(title.as_deref()))
        {
            return self.reject(
                request,
                AcpPermissionDecision {
                    outcome: "reject",
                    reason: "process_execution_disabled_by_execution_profile".to_string(),
                    tool_call_id,
                    kind,
                    path: None,
                },
            );
        }

        let Some(allow_option) = allow_once_option(request) else {
            self.record(AcpPermissionDecision {
                outcome: "reject",
                reason: "no_allow_option_in_request".to_string(),
                tool_call_id,
                kind,
                path: None,
            });
            return PermissionOutcome::Cancelled;
        };

        let scope = self.request_scope(request);
        if self.grant_matches(&scope) {
            self.record(AcpPermissionDecision {
                outcome: "allow_always",
                reason: "session_grant_matches".to_string(),
                tool_call_id,
                kind,
                path: scope.path_scope.clone(),
            });
            return PermissionOutcome::Selected {
                option_id: allow_option,
            };
        }

        if self.mode.is_interactive() {
            if let Some(interaction) = self.interaction.as_ref() {
                match interaction
                    .ask_permission(&request.session_id, request, scope.clone())
                    .await
                {
                    Some(AcpPermissionDecisionKind::AllowOnce) => {
                        self.record(AcpPermissionDecision {
                            outcome: "allow_once",
                            reason: "operator_approved_once".to_string(),
                            tool_call_id,
                            kind,
                            path: None,
                        });
                        return PermissionOutcome::Selected {
                            option_id: allow_option,
                        };
                    }
                    Some(AcpPermissionDecisionKind::AllowAlways) => {
                        self.record(AcpPermissionDecision {
                            outcome: "allow_always",
                            reason: "operator_approved_for_session".to_string(),
                            tool_call_id,
                            kind,
                            path: scope.path_scope.clone(),
                        });
                        self.record_grant(scope);
                        return PermissionOutcome::Selected {
                            option_id: allow_always_option(request).unwrap_or(allow_option),
                        };
                    }
                    Some(AcpPermissionDecisionKind::RejectOnce) => {
                        return self.reject(
                            request,
                            AcpPermissionDecision {
                                outcome: "reject",
                                reason: "operator_rejected".to_string(),
                                tool_call_id,
                                kind,
                                path: None,
                            },
                        );
                    }
                    Some(AcpPermissionDecisionKind::RejectAlways) => {
                        return self.reject(
                            request,
                            AcpPermissionDecision {
                                outcome: "reject",
                                reason: "operator_rejected_always".to_string(),
                                tool_call_id,
                                kind,
                                path: None,
                            },
                        );
                    }
                    None => {
                        return self.reject(
                            request,
                            AcpPermissionDecision {
                                outcome: "reject",
                                reason: "interaction_timeout_or_cancelled".to_string(),
                                tool_call_id,
                                kind,
                                path: None,
                            },
                        );
                    }
                }
            }
        }

        self.record(AcpPermissionDecision {
            outcome: "allow_once",
            reason: "request_stays_inside_the_bound_execution_scope".to_string(),
            tool_call_id,
            kind,
            path: None,
        });
        PermissionOutcome::Selected {
            option_id: allow_option,
        }
    }

    fn request_scope(&self, request: &PermissionRequest) -> AcpGrantScope {
        let kind = string_field(&request.tool_call, "kind")
            .map(|kind| kind.to_ascii_lowercase())
            .filter(|kind| !kind.is_empty());
        let mut paths = candidate_paths(&request.tool_call);
        paths.sort();
        paths.dedup();
        AcpGrantScope {
            tool_kind: kind,
            path_scope: (!paths.is_empty()).then(|| paths.join("\n")),
        }
    }

    fn grant_matches(&self, scope: &AcpGrantScope) -> bool {
        self.grants
            .lock()
            .map(|grants| {
                grants
                    .iter()
                    .any(|grant| scope.matches_grant(grant, &self.trust_domain))
            })
            .unwrap_or(false)
    }

    fn record_grant(&self, scope: AcpGrantScope) {
        if let Ok(mut grants) = self.grants.lock() {
            let grant = scope.to_grant(&self.trust_domain);
            if !grants.iter().any(|existing| *existing == grant) {
                grants.push(grant);
            }
        }
    }

    fn reject(
        &self,
        request: &PermissionRequest,
        decision: AcpPermissionDecision,
    ) -> PermissionOutcome {
        self.record(decision);
        reject_option(request)
            .map(|option_id| PermissionOutcome::Selected { option_id })
            .unwrap_or(PermissionOutcome::Cancelled)
    }

    /// Whether a path stays inside one of the bound roots.
    fn path_is_bound(&self, path: &str) -> bool {
        let candidate = Path::new(path);
        if candidate
            .components()
            .any(|component| component == std::path::Component::ParentDir)
        {
            return false;
        }
        if candidate.is_absolute() {
            return self.roots.iter().any(|root| candidate.starts_with(root));
        }
        // The harness resolves relative paths against the bound cwd. Reject
        // traversal explicitly rather than assuming the peer normalizes it.
        true
    }
}

#[async_trait::async_trait]
impl AcpClientHandler for AcpPermissionGate {
    async fn request_permission(&self, request: PermissionRequest) -> PermissionOutcome {
        self.decide(&request).await
    }

    async fn create_elicitation(
        &self,
        request: ElicitationRequest,
    ) -> Result<holon_acp::ElicitationResponse, holon_acp::AcpError> {
        if !request.is_form() {
            return Err(holon_acp::AcpError::UnsupportedCapability {
                capability: "elicitation.url".to_string(),
            });
        }
        if !self.mode.is_interactive() {
            return Err(holon_acp::AcpError::UnsupportedCapability {
                capability: "elicitation".to_string(),
            });
        }
        let Some(interaction) = self.interaction.as_ref() else {
            return Err(holon_acp::AcpError::UnsupportedCapability {
                capability: "elicitation".to_string(),
            });
        };
        match interaction
            .ask_elicitation(&request.session_id, &request)
            .await
        {
            Some(AcpInteractionResolution::Elicitation(response)) => Ok(response),
            Some(AcpInteractionResolution::Permission(_)) => Err(holon_acp::AcpError::Protocol(
                "permission decision resolved an elicitation request".to_string(),
            )),
            // Timeout and cancellation both fall back to a structured decline,
            // never to an unbounded wait.
            None => Ok(holon_acp::ElicitationResponse::Decline),
        }
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

fn is_write_kind(kind: Option<&str>) -> bool {
    let Some(kind) = kind else { return false };
    let kind = kind.to_ascii_lowercase();
    [
        "edit",
        "write",
        "create",
        "delete",
        "move",
        "patch",
        "apply_patch",
        "notebook",
        "rename",
    ]
    .iter()
    .any(|candidate| kind.contains(candidate))
}

fn is_process_kind(kind: Option<&str>) -> bool {
    let Some(kind) = kind else { return false };
    let kind = kind.to_ascii_lowercase();
    ["execute", "terminal", "command", "shell", "run"]
        .iter()
        .any(|candidate| kind.contains(candidate))
}

/// Candidate file paths a harness request refers to.
fn candidate_paths(tool_call: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut push_value = |value: &Value| {
        if let Some(path) = value.as_str() {
            if !path.is_empty() {
                paths.push(path.to_string());
            }
        }
    };
    if let Some(raw_input) = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("raw_input"))
    {
        for key in ["path", "file_path", "filePath", "paths", "files"] {
            match raw_input.get(key) {
                Some(Value::Array(items)) => items.iter().for_each(|item| push_value(item)),
                Some(value) => push_value(value),
                None => {}
            }
        }
    }
    if let Some(Value::Array(locations)) = tool_call.get("locations") {
        for location in locations {
            push_value(&location.get("path").cloned().unwrap_or(Value::Null));
        }
    }
    paths
}

/// The request option that grants a single execution.
fn allow_once_option(request: &PermissionRequest) -> Option<String> {
    request
        .options
        .iter()
        .find(|option| option.option_id.eq_ignore_ascii_case("allow_once"))
        .or_else(|| {
            request.options.iter().find(|option| {
                let id = option.option_id.to_ascii_lowercase();
                let name = option.name.to_ascii_lowercase();
                (id.contains("allow")
                    || id.contains("approve")
                    || name.contains("allow")
                    || name.contains("approve"))
                    && (id.contains("once") || name.contains("once"))
            })
        })
        .map(|option| option.option_id.clone())
}

/// The request option that grants the same approval for the rest of the
/// session. The gate only records a session grant when an operator explicitly
/// chose this option.
fn allow_always_option(request: &PermissionRequest) -> Option<String> {
    request
        .options
        .iter()
        .find(|option| {
            let id = option.option_id.to_ascii_lowercase();
            let name = option.name.to_ascii_lowercase();
            (id.contains("allow")
                || id.contains("approve")
                || name.contains("allow")
                || name.contains("approve"))
                && (id.contains("always")
                    || id.contains("session")
                    || id.contains("persist")
                    || name.contains("always")
                    || name.contains("session"))
        })
        .map(|option| option.option_id.clone())
}

/// The request option that denies a single execution.
fn reject_option(request: &PermissionRequest) -> Option<String> {
    request
        .options
        .iter()
        .find(|option| {
            let id = option.option_id.to_ascii_lowercase();
            let name = option.name.to_ascii_lowercase();
            id.contains("reject") || id.contains("deny") || name.contains("reject")
        })
        .map(|option| option.option_id.clone())
}

/// Operator-facing channel for one interactive ACP turn.
#[async_trait::async_trait]
pub(crate) trait AcpInteractionChannel: Send + Sync {
    async fn ask_permission(
        &self,
        session_id: &str,
        request: &PermissionRequest,
        scope: AcpGrantScope,
    ) -> Option<AcpPermissionDecisionKind>;

    async fn ask_elicitation(
        &self,
        session_id: &str,
        request: &ElicitationRequest,
    ) -> Option<AcpInteractionResolution>;
}

/// Bridges ACP reverse requests to the runtime's pending-interaction registry.
///
pub(crate) struct AcpInteractionBroker {
    runtime: std::sync::Weak<super::RuntimeInner>,
    agent_id: String,
    timeout: Duration,
}

impl AcpInteractionBroker {
    pub(crate) fn new(
        runtime: std::sync::Weak<super::RuntimeInner>,
        agent_id: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            runtime,
            agent_id: agent_id.into(),
            timeout,
        }
    }

    fn runtime(&self) -> Option<super::RuntimeHandle> {
        self.runtime
            .upgrade()
            .map(|inner| super::RuntimeHandle { inner })
    }

    async fn broker_permission(
        &self,
        session_id: &str,
        request: &PermissionRequest,
        scope: AcpGrantScope,
    ) -> Option<AcpPermissionDecisionKind> {
        match self
            .ask(
                session_id,
                AcpInteractionRequest::Permission {
                    tool_call: request.tool_call.clone(),
                    options: request.options.clone(),
                    scope,
                },
            )
            .await
        {
            Some(AcpInteractionResolution::Permission(decision)) => Some(decision),
            Some(AcpInteractionResolution::Elicitation(_)) | None => None,
        }
    }

    async fn broker_elicitation(
        &self,
        session_id: &str,
        request: &ElicitationRequest,
    ) -> Option<AcpInteractionResolution> {
        self.ask(
            session_id,
            AcpInteractionRequest::Elicitation {
                message: request.message.clone(),
                requested_schema: request.requested_schema.clone(),
                tool_call_id: request.tool_call_id.clone(),
            },
        )
        .await
    }

    async fn ask(
        &self,
        session_id: &str,
        request: AcpInteractionRequest,
    ) -> Option<AcpInteractionResolution> {
        let runtime = self.runtime()?;
        let (responder, receiver) = tokio::sync::oneshot::channel();
        let id = crate::ids::runtime_id("acpint");
        let pending = PendingAcpInteraction {
            id: id.clone(),
            agent_id: self.agent_id.clone(),
            session_id: session_id.to_string(),
            created_at: chrono::Utc::now(),
            request,
            responder,
            roster_prompt: None,
        };
        // Arm before the registration's audit await so a cancelled or failed
        // audit cannot leave an unreachable interaction in the registry.
        let guard = PendingInteractionGuard::new(Arc::clone(&runtime.inner), id.clone());
        if let Err(error) = runtime.register_acp_interaction(pending).await {
            tracing::warn!(%error, "failed to register ACP interaction");
            return None;
        }
        // Keep the registry entry and the waiting future paired: if this turn
        // is cancelled and the future is dropped, the guard removes the entry.
        match tokio::time::timeout(self.timeout, receiver).await {
            Ok(Ok(resolution)) => {
                guard.disarm();
                Some(resolution)
            }
            // Operator channel closed (runtime teardown): fall back and leave
            // the registry clean.
            Ok(Err(_)) => {
                runtime
                    .settle_acp_interaction(&id, AcpSettledReason::Cancelled)
                    .await;
                guard.disarm();
                None
            }
            // Bound elapsed: fall back deterministically and drop the entry so
            // the pending list only ever reports interactions still awaiting an
            // operator answer.
            Err(_) => {
                runtime
                    .settle_acp_interaction(&id, AcpSettledReason::TimedOut)
                    .await;
                guard.disarm();
                None
            }
        }
    }
}

/// Removes a pending interaction when the asking future is dropped.
///
/// `ask` disarms the guard after every normal settlement (answer, timeout, or
/// channel close). It fires only when the turn future itself is cancelled, so
/// a dropped future cannot leak a stale pending interaction.
struct PendingInteractionGuard {
    runtime: Arc<super::RuntimeInner>,
    id: String,
    armed: bool,
}

impl PendingInteractionGuard {
    fn new(runtime: Arc<super::RuntimeInner>, id: String) -> Self {
        Self {
            runtime,
            id,
            armed: true,
        }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for PendingInteractionGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let id = std::mem::take(&mut self.id);
        // Fast path: the registry lock is usually uncontended on cancellation.
        if let Ok(mut pending) = runtime.acp_interactions.try_lock() {
            if pending.remove(&id).is_some() {
                if let Ok(mut settled) = runtime.acp_settled_interactions.try_lock() {
                    insert_settled_interaction(&mut settled, id, AcpSettledReason::Cancelled);
                }
            }
            return;
        }
        // Slow path: hand the removal to a task that can await the lock.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if runtime.acp_interactions.lock().await.remove(&id).is_some() {
                    let mut settled = runtime.acp_settled_interactions.lock().await;
                    insert_settled_interaction(&mut settled, id, AcpSettledReason::Cancelled);
                }
            });
        }
    }
}

#[async_trait::async_trait]
impl AcpInteractionChannel for AcpInteractionBroker {
    async fn ask_permission(
        &self,
        session_id: &str,
        request: &PermissionRequest,
        scope: AcpGrantScope,
    ) -> Option<AcpPermissionDecisionKind> {
        self.broker_permission(session_id, request, scope).await
    }

    async fn ask_elicitation(
        &self,
        session_id: &str,
        request: &ElicitationRequest,
    ) -> Option<AcpInteractionResolution> {
        self.broker_elicitation(session_id, request).await
    }
}

impl super::RuntimeHandle {
    async fn register_acp_interaction(&self, mut pending: PendingAcpInteraction) -> Result<()> {
        ensure!(
            pending.agent_id == self.instance_agent_id(),
            "ACP interaction agent does not match the runtime agent"
        );
        let interaction_id = pending.id.clone();
        let view = pending.to_value();
        {
            let mut registry = self.inner.acp_interactions.lock().await;
            if let Some(bridge) = &self.inner.host_bridge {
                let reason = match &pending.request {
                    AcpInteractionRequest::Permission { .. } => "ACP permission approval required",
                    AcpInteractionRequest::Elicitation { .. } => {
                        "ACP elicitation response required"
                    }
                };
                pending.roster_prompt = bridge.track_roster_prompt(
                    &pending.agent_id,
                    &interaction_id,
                    pending.created_at,
                    reason,
                );
            }
            registry.insert(interaction_id.clone(), pending);
        }
        self.append_audit_event(
            "acp_interaction_requested",
            json!({
                "driver": "acp",
                "interaction_id": interaction_id,
                "interaction": view,
            }),
        )
        .await
    }

    /// Pending operator-facing ACP interactions for this agent.
    pub async fn pending_acp_interactions(&self) -> Vec<Value> {
        let agent_id = self.instance_agent_id();
        let interactions = self.inner.acp_interactions.lock().await;
        interactions
            .values()
            .filter(|pending| pending.agent_id == agent_id)
            .map(PendingAcpInteraction::to_value)
            .collect()
    }

    /// Resolve a pending interaction from an operator-facing JSON body.
    ///
    /// Permission bodies use `{"decision": "allow_once" | "allow_always" |
    /// "reject_once" | "reject_always"}`. Elicitation bodies use
    /// `{"action": "accept", "content": {...}}`, `{"action": "decline"}`, or
    /// `{"action": "cancel"}`.
    pub async fn resolve_acp_interaction_decision(
        &self,
        interaction_id: &str,
        body: &Value,
    ) -> Result<AcpInteractionOutcome> {
        let resolution = parse_interaction_resolution(body)?;
        self.resolve_acp_interaction(interaction_id, resolution)
            .await
    }

    /// Remove a still-pending interaction and record why it settled.
    ///
    /// Used by the timeout, channel-close, and cancellation paths so the
    /// pending list never reports an interaction that is no longer waiting.
    async fn settle_acp_interaction(&self, interaction_id: &str, reason: AcpSettledReason) {
        let removed = self
            .inner
            .acp_interactions
            .lock()
            .await
            .remove(interaction_id)
            .is_some();
        if removed {
            self.record_acp_interaction_settled(interaction_id, reason)
                .await;
        }
    }

    async fn record_acp_interaction_settled(&self, interaction_id: &str, reason: AcpSettledReason) {
        let mut settled = self.inner.acp_settled_interactions.lock().await;
        insert_settled_interaction(&mut settled, interaction_id.to_string(), reason);
    }

    async fn acp_interaction_settled_outcome(&self, interaction_id: &str) -> AcpInteractionOutcome {
        let settled = self.inner.acp_settled_interactions.lock().await;
        match settled.get(interaction_id) {
            Some(entry) => AcpInteractionOutcome::AlreadySettled(entry.reason.as_str()),
            None => AcpInteractionOutcome::Unknown,
        }
    }

    /// Resolve one pending ACP interaction.
    ///
    /// A late resolution never creates authority; the gate has already applied
    /// its timeout fallback. The returned outcome lets the control plane explain
    /// an already-settled interaction instead of pretending it never existed.
    pub(crate) async fn resolve_acp_interaction(
        &self,
        interaction_id: &str,
        resolution: AcpInteractionResolution,
    ) -> Result<AcpInteractionOutcome> {
        let pending = {
            let mut interactions = self.inner.acp_interactions.lock().await;
            let Some(existing) = interactions.get(interaction_id) else {
                drop(interactions);
                return Ok(self.acp_interaction_settled_outcome(interaction_id).await);
            };
            if existing.agent_id != self.instance_agent_id() {
                return Ok(AcpInteractionOutcome::Unknown);
            }
            let expected_kind = existing.request.kind();
            let actual_kind = match &resolution {
                AcpInteractionResolution::Permission(_) => "permission",
                AcpInteractionResolution::Elicitation(_) => "elicitation",
            };
            if expected_kind != actual_kind {
                return Err(anyhow!(
                    "interaction `{interaction_id}` is `{expected_kind}`, not `{actual_kind}`"
                ));
            }
            let mut pending = interactions
                .remove(interaction_id)
                .context("checked ACP interaction must still be pending")?;
            drop(pending.roster_prompt.take());
            pending
        };
        let accepted = pending.responder.send(resolution.clone()).is_ok();
        if accepted {
            self.record_acp_interaction_settled(interaction_id, AcpSettledReason::Resolved)
                .await;
        } else {
            // The waiter is gone; treat it like a timeout so a follow-up answer
            // is not mistaken for authority.
            self.record_acp_interaction_settled(interaction_id, AcpSettledReason::TimedOut)
                .await;
        }
        self.append_audit_event(
            "acp_interaction_resolved",
            json!({
                "driver": "acp",
                "interaction_id": interaction_id,
                "resolution": match &resolution {
                    AcpInteractionResolution::Permission(decision) => json!({
                        "kind": "permission",
                        "decision": match decision {
                            AcpPermissionDecisionKind::AllowOnce => "allow_once",
                            AcpPermissionDecisionKind::AllowAlways => "allow_always",
                            AcpPermissionDecisionKind::RejectOnce => "reject_once",
                            AcpPermissionDecisionKind::RejectAlways => "reject_always",
                        },
                    }),
                    AcpInteractionResolution::Elicitation(response) => json!({
                        "kind": "elicitation",
                        "response": response.to_value().unwrap_or(Value::Null),
                    }),
                },
                "accepted": accepted,
            }),
        )
        .await?;
        Ok(if accepted {
            AcpInteractionOutcome::Resolved
        } else {
            AcpInteractionOutcome::AlreadySettled("timed_out")
        })
    }
}

/// Ledger projection of one ACP turn.
pub(crate) struct AcpTurnProjection {
    /// Canonical model blocks for the settled turn.
    pub blocks: Vec<ModelBlock>,
    /// Final assistant text produced by the harness.
    pub text: String,
    /// Session-level context and cost evidence.
    pub usage: Option<Value>,
    /// Non-model evidence (plans, capabilities, unknown variants).
    pub evidence: Vec<Value>,
}

impl AcpTurnProjection {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            text: String::new(),
            usage: None,
            evidence: Vec::new(),
        }
    }
}

/// Turn-dimension binding resolved before an ACP turn runs.
///
/// ACP assistant rounds must carry the same turn keys as a native round so
/// turn-scoped transcript reads, turn revisions, and the agent-message reply
/// gate can find them. The settle path resolves this once and passes it in;
/// the evidence writer never re-reads mutable agent state on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AcpTurnMetadata {
    pub(crate) turn_id: String,
    pub(crate) turn_index: u64,
    pub(crate) work_item_id: Option<String>,
    pub(crate) authority_class: crate::types::AuthorityClass,
    pub(crate) prior_recovery_summary: Option<String>,
}

impl AcpTurnMetadata {
    /// Resolve the turn binding with the same precedence `build_turn_record`
    /// uses: execution binding, then the turn's work item, then the agent's.
    ///
    /// `current_turn_id` must already be assigned. Synthesizing one here would
    /// split the evidence identity from the terminal identity.
    pub(crate) fn resolve(
        current_turn_id: Option<&str>,
        turn_index: u64,
        execution_work_item_id: Option<Option<&str>>,
        current_turn_work_item_id: Option<&str>,
        current_work_item_id: Option<&str>,
        authority_class: crate::types::AuthorityClass,
    ) -> Result<Self> {
        let turn_id = current_turn_id
            .map(str::trim)
            .filter(|turn_id| !turn_id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                anyhow!("ACP turn has no current_turn_id; refusing to synthesize a turn identity")
            })?;
        let work_item_id = match execution_work_item_id {
            // An execution binding is authoritative even when it carries no
            // work item, exactly like `build_turn_record`.
            Some(work_item_id) => work_item_id.map(str::to_owned),
            None => current_turn_work_item_id
                .map(str::to_owned)
                .or_else(|| current_work_item_id.map(str::to_owned)),
        };
        Ok(Self {
            turn_id,
            turn_index,
            work_item_id,
            authority_class,
            prior_recovery_summary: None,
        })
    }

    pub(crate) fn with_prior_recovery_summary(mut self, summary: Option<String>) -> Self {
        self.prior_recovery_summary = summary;
        self
    }
}

/// Build the ACP assistant-round entry for one settled turn.
///
/// The turn keys mirror a native assistant round so every turn-scoped reader
/// sees one shape regardless of execution driver.
fn acp_assistant_round_entry(
    agent_id: &str,
    projection: &AcpTurnProjection,
    stop_reason: &str,
    permission_decisions: Vec<Value>,
    session_id: &str,
    turn: &AcpTurnMetadata,
) -> crate::types::TranscriptEntry {
    crate::types::TranscriptEntry {
        stop_reason: Some(stop_reason.to_string()),
        // `usage_update` reports session context occupancy, never a
        // per-turn token delta, so the turn counters stay absent.
        input_tokens: None,
        output_tokens: None,
        ..crate::types::TranscriptEntry::new(
            agent_id.to_string(),
            crate::types::TranscriptEntryKind::AssistantRound,
            Some(1),
            None,
            json!({
                "driver": "acp",
                "session_id": session_id,
                "turn_id": turn.turn_id,
                "turn_index": turn.turn_index,
                "work_item_id": turn.work_item_id,
                "round_purpose": "agent_response",
                "visibility": "operator_visible",
                "blocks": projection.blocks,
                "usage": projection.usage,
                "evidence": projection.evidence,
                "permission_decisions": permission_decisions,
            }),
        )
    }
}

const ACP_TOOL_SUMMARY_MAX_CHARS: usize = 200;
const ACP_TOOL_PAYLOAD_MAX_BYTES: usize = 16 * 1024;
const ACP_TOOL_PAYLOAD_PREVIEW_CHARS: usize = 4000;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in text.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

fn acp_tool_name(kind: Option<&str>) -> String {
    match kind {
        Some(
            kind @ ("read" | "edit" | "delete" | "move" | "search" | "execute" | "think" | "fetch"
            | "switch_mode"),
        ) => format!("ACP tool ({kind})"),
        _ => "ACP tool".to_string(),
    }
}

fn acp_tool_payload_name(extra: &Map<String, Value>) -> Option<String> {
    extra
        .get("toolName")
        .or_else(|| extra.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| truncate_chars(name, ACP_TOOL_SUMMARY_MAX_CHARS))
}

fn acp_tool_summary(
    title: Option<&str>,
    payload_name: Option<&str>,
    fallback_tool_name: &str,
) -> String {
    title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(|title| truncate_chars(title, ACP_TOOL_SUMMARY_MAX_CHARS))
        .or_else(|| payload_name.map(|name| truncate_chars(name, ACP_TOOL_SUMMARY_MAX_CHARS)))
        .unwrap_or_else(|| fallback_tool_name.to_string())
}

fn bound_acp_tool_payload(value: &Value) -> Value {
    let serialized = match serde_json::to_string(value) {
        Ok(serialized) => serialized,
        Err(_) => return Value::Null,
    };
    if serialized.len() <= ACP_TOOL_PAYLOAD_MAX_BYTES {
        return value.clone();
    }
    json!({
        "truncated": true,
        "original_bytes": serialized.len(),
        "preview": truncate_chars(&serialized, ACP_TOOL_PAYLOAD_PREVIEW_CHARS),
    })
}

/// Live activity uses the same transcript and tool sources as the conversation
/// feed. The assistant row becomes the settled round; the tool rows are only
/// observations, never Holon dispatches.
struct AcpLiveProgress {
    assistant: TranscriptEntry,
    text: String,
    text_chars: usize,
    tools: BTreeMap<String, ToolExecutionRecord>,
}

impl AcpLiveProgress {
    fn new(agent_id: &str, session_id: &str, turn: &AcpTurnMetadata) -> Self {
        let mut assistant = acp_assistant_round_entry(
            agent_id,
            &AcpTurnProjection::new(),
            "",
            Vec::new(),
            session_id,
            turn,
        );
        assistant.stop_reason = None;
        Self {
            assistant,
            text: String::new(),
            text_chars: 0,
            tools: BTreeMap::new(),
        }
    }

    async fn record(
        &mut self,
        runtime: &super::RuntimeHandle,
        turn: &AcpTurnMetadata,
        update: &SessionUpdate,
    ) -> Result<bool> {
        let (call_id, kind, status, title, payload_name, raw_input, raw_output) = match update {
            SessionUpdate::AgentMessageChunk { content } => {
                if let Some(text) = content.as_text() {
                    // Bound live writes to the conversation preview; settled
                    // evidence still contains the original text.
                    const PREVIEW_CHARS: usize = 4000;
                    let old_len = self.text.len();
                    for ch in text.chars().take(PREVIEW_CHARS - self.text_chars) {
                        self.text.push(ch);
                        self.text_chars += 1;
                    }
                    if self.text.len() != old_len && !self.text.trim().is_empty() {
                        self.assistant.data["blocks"] = json!([ModelBlock::Text {
                            text: self.text.clone()
                        }]);
                        runtime.persist_transcript_evidence(&self.assistant).await?;
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            SessionUpdate::ToolCall { tool_call } => (
                &tool_call.tool_call_id,
                tool_call.kind.as_deref(),
                Some(
                    tool_call
                        .status
                        .as_ref()
                        .unwrap_or(&ToolCallStatus::Pending),
                ),
                tool_call.title.as_deref(),
                acp_tool_payload_name(&tool_call.extra),
                tool_call.raw_input.as_ref(),
                tool_call.raw_output.as_ref().or(tool_call.content.as_ref()),
            ),
            SessionUpdate::ToolCallUpdate { tool_call_update } => (
                &tool_call_update.tool_call_id,
                tool_call_update.kind.as_deref(),
                tool_call_update.status.as_ref(),
                tool_call_update.title.as_deref(),
                acp_tool_payload_name(&tool_call_update.extra),
                tool_call_update.raw_input.as_ref(),
                tool_call_update
                    .raw_output
                    .as_ref()
                    .or(tool_call_update.content.as_ref()),
            ),
            _ => return Ok(false),
        };
        let status = match status {
            Some(ToolCallStatus::Pending | ToolCallStatus::InProgress) => {
                // Pending is reserved for native external-command attempts.
                Some(ToolExecutionStatus::Deferred)
            }
            Some(ToolCallStatus::Completed) => Some(ToolExecutionStatus::Success),
            Some(ToolCallStatus::Failed) => Some(ToolExecutionStatus::Error),
            Some(ToolCallStatus::Unknown) | None => None,
        };
        if call_id.is_empty() {
            return Ok(false);
        }
        let now = runtime.now();
        if let Some(record) = self.tools.get_mut(call_id) {
            if matches!(status, Some(ToolExecutionStatus::Deferred))
                && record.completed_at.is_some()
            {
                return Ok(false);
            }
            let mut changed = false;
            if let Some(next_status) = status {
                if record.status != next_status {
                    record.status = next_status;
                    if record.status != ToolExecutionStatus::Deferred {
                        record.completed_at = Some(now);
                        record.duration_ms = now
                            .signed_duration_since(record.created_at)
                            .num_milliseconds()
                            .max(0) as u64;
                    }
                    changed = true;
                }
            }
            if let Some(title) = title.map(str::trim).filter(|title| !title.is_empty()) {
                let next_summary = truncate_chars(title, ACP_TOOL_SUMMARY_MAX_CHARS);
                if record.summary != next_summary {
                    record.summary = next_summary;
                    changed = true;
                }
            } else if let Some(name) = payload_name.as_deref() {
                if record.summary == record.tool_name && record.summary != name {
                    record.summary = name.to_string();
                    changed = true;
                }
            }
            if let Some(input) = raw_input {
                let bounded = bound_acp_tool_payload(input);
                if record.input != bounded {
                    record.input = bounded;
                    changed = true;
                }
            }
            if let Some(output) = raw_output {
                let bounded = bound_acp_tool_payload(output);
                if record.output != bounded {
                    record.output = bounded;
                    changed = true;
                }
            }
            if !changed {
                return Ok(false);
            }
            runtime.persist_tool_execution_evidence(record).await?;
            return Ok(true);
        }

        let Some(status) = status else {
            return Ok(false);
        };
        let tool_name = acp_tool_name(kind);
        let summary = acp_tool_summary(title, payload_name.as_deref(), &tool_name);
        let record = ToolExecutionRecord {
            id: crate::ids::tool_execution_id(),
            agent_id: self.assistant.agent_id.clone(),
            work_item_id: turn.work_item_id.clone(),
            turn_index: turn.turn_index,
            turn_id: Some(turn.turn_id.clone()),
            tool_name,
            created_at: now,
            completed_at: (status != ToolExecutionStatus::Deferred).then_some(now),
            duration_ms: 0,
            authority_class: AuthorityClass::ExternalEvidence,
            status,
            input: raw_input.map(bound_acp_tool_payload).unwrap_or(Value::Null),
            output: raw_output
                .map(bound_acp_tool_payload)
                .unwrap_or(Value::Null),
            summary,
            call_binding: None,
            invocation_surface: Some("acp".into()),
        };
        runtime.persist_tool_execution_evidence(&record).await?;
        self.tools.insert(call_id.clone(), record);
        Ok(true)
    }
}

/// Project one `session/update` stream into ledger blocks and evidence.
fn project_updates(updates: &[SessionUpdate]) -> AcpTurnProjection {
    let mut projection = AcpTurnProjection::new();
    let mut message = String::new();
    for update in updates {
        match update {
            SessionUpdate::AgentMessageChunk { content } => {
                if let Some(text) = content.as_text() {
                    message.push_str(text);
                    if let Some(ModelBlock::Text { text: previous }) = projection.blocks.last_mut()
                    {
                        previous.push_str(text);
                    } else {
                        projection.blocks.push(ModelBlock::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            SessionUpdate::AgentThoughtChunk { content } => {
                if let Some(text) = content.as_text() {
                    if let Some(ModelBlock::ReasoningText { text: previous }) =
                        projection.blocks.last_mut()
                    {
                        previous.push_str(text);
                    } else {
                        projection.blocks.push(ModelBlock::ReasoningText {
                            text: text.to_string(),
                        });
                    }
                }
            }
            SessionUpdate::ToolCall { tool_call } => {
                projection.blocks.push(tool_use_block(tool_call));
            }
            SessionUpdate::ToolCallUpdate { tool_call_update } => {
                projection.blocks.push(tool_result_block(tool_call_update));
            }
            SessionUpdate::UsageUpdate { used, size, cost } => {
                projection.usage = Some(json!({
                    "used": used,
                    "size": size,
                    "cost": cost,
                    "scope": "acp_session_context_window",
                }));
            }
            SessionUpdate::Plan { entries } => {
                projection.evidence.push(json!({
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "kind": "plan",
                    "entries": entries,
                }));
            }
            SessionUpdate::SubagentUpdate {
                session_id,
                title,
                description,
                state,
            } => {
                // Patch evidence only. The harness owns these child sessions;
                // Holon never mirrors them into its own supervision tree.
                projection.evidence.push(json!({
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "kind": "subagents",
                    "session_update": "subagent_update",
                    "update": {
                        "sessionId": session_id,
                        "title": title,
                        "description": description,
                        "state": state,
                    },
                }));
            }
            SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                projection.evidence.push(json!({
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "kind": "current_mode",
                    "mode_id": current_mode_id,
                }));
            }
            SessionUpdate::AvailableCommandsUpdate { available_commands } => {
                projection.evidence.push(json!({
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "kind": "available_commands",
                    "commands": available_commands,
                }));
            }
            SessionUpdate::ConfigOptionUpdate { .. } => {}
            SessionUpdate::Unknown => {
                projection.evidence.push(json!({
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "kind": "unknown_session_update",
                }));
            }
        }
    }
    projection.text = message.trim().to_string();
    projection
}

fn tool_use_block(tool_call: &ToolCall) -> ModelBlock {
    let name = tool_call
        .kind
        .clone()
        .or_else(|| tool_call.title.clone())
        .unwrap_or_else(|| "acp_tool".to_string());
    ModelBlock::ProviderToolUse {
        id: tool_call.tool_call_id.clone(),
        name,
        input: tool_call.raw_input.clone().unwrap_or(Value::Null),
        status: tool_call
            .status
            .as_ref()
            .map(status_label)
            .map(|label| label.to_string()),
        provider_data: Some(ProviderBlockData {
            format: ACP_PROVIDER_DATA_FORMAT.to_string(),
            payload: serde_json::to_value(tool_call).unwrap_or(Value::Null),
        }),
    }
}

fn tool_result_block(tool_call_update: &ToolCallUpdate) -> ModelBlock {
    let content = tool_call_update
        .raw_output
        .clone()
        .or_else(|| tool_call_update.content.clone())
        .unwrap_or(Value::Null);
    ModelBlock::ProviderToolResult {
        tool_use_id: Some(tool_call_update.tool_call_id.clone()),
        content,
        is_error: matches!(tool_call_update.status, Some(ToolCallStatus::Failed)),
        status: tool_call_update
            .status
            .as_ref()
            .map(status_label)
            .map(|label| label.to_string()),
        provider_data: Some(ProviderBlockData {
            format: ACP_PROVIDER_DATA_FORMAT.to_string(),
            payload: serde_json::to_value(tool_call_update).unwrap_or(Value::Null),
        }),
    }
}

fn status_label(status: &ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        ToolCallStatus::Unknown => "unknown",
    }
}

/// Stop reason of one ACP turn as recorded in the ledger.
fn stop_reason_label(stop_reason: &StopReason) -> &'static str {
    match stop_reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurnRequests => "max_turn_requests",
        StopReason::Refusal => "refusal",
        StopReason::Cancelled => "cancelled",
        StopReason::Unknown => "unknown",
    }
}

/// The resolved harness profile for one ACP turn.
struct ResolvedProfile {
    spec: AcpHarnessSpec,
    role: Option<String>,
    session_options: holon_acp::harness::SessionOptions,
    /// Allowlisted environment variables forwarded from the host process.
    host_env: BTreeMap<String, String>,
    /// Explicit environment overrides declared on `runtime.acp.profiles.<name>.env`.
    profile_env: BTreeMap<String, String>,
    sandbox: SandboxMode,
    permission_mode: AcpPermissionMode,
    interaction_timeout: Duration,
    /// Whether the launch suppresses the harness' own upstream telemetry.
    disable_telemetry: bool,
    /// Optional harness log file path passed via `LaunchRequest.log_file`.
    log_file: Option<String>,
    /// Whether the launch may pass the profile's declared permission-bypass
    /// flag. The static gate still rejects any undeclared bypass argument.
    dangerously_skip_permissions: bool,
    /// Where `dangerously_skip_permissions` came from, for audit evidence.
    permission_bypass_source: AcpPermissionBypassSource,
}

/// Where the permission-bypass decision came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcpPermissionBypassSource {
    /// `acp.profiles.<name>.dangerously_skip_permissions` is unset.
    ProfileDefault,
    /// The profile sets no bypass switch and `permission_mode` is
    /// `interactive`, so the bypass stays closed to keep operator approval.
    InteractiveDefault,
    /// The profile configuration sets the switch explicitly.
    Config,
}

impl AcpPermissionBypassSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProfileDefault => "profile_default",
            Self::InteractiveDefault => "interactive_default",
            Self::Config => "config",
        }
    }
}

/// Resolve the harness profile, its overrides, and the injected environment.
fn resolve_profile(
    config: &crate::config::AcpConfigFile,
    binding: &AcpDriverBinding,
    execution: &EffectiveExecution,
) -> Result<ResolvedProfile> {
    resolve_profile_with_host_env(config, binding, execution, &current_process_env())
}

fn resolve_profile_with_host_env(
    config: &crate::config::AcpConfigFile,
    binding: &AcpDriverBinding,
    execution: &EffectiveExecution,
    process_env: &BTreeMap<String, String>,
) -> Result<ResolvedProfile> {
    let registry = holon_acp::AcpHarnessRegistry::with_builtin_profiles();
    let mut spec = registry
        .get(&binding.profile)
        .cloned()
        .ok_or_else(|| anyhow!("unknown ACP harness profile `{}`", binding.profile))?;

    let overrides = config.profile(&binding.profile);
    if let Some(overrides) = overrides {
        if let Some(program) = &overrides.program {
            spec.program = program.clone();
        }
        if let Some(args) = &overrides.args {
            let mut merged = args.clone();
            merged.extend(spec.default_args.iter().cloned());
            spec.default_args = merged;
        }
    }

    let role = binding
        .role
        .clone()
        .or_else(|| overrides.and_then(|profile| profile.role.clone()));
    let thinking_level = overrides
        .and_then(|profile| profile.thinking_level.as_deref())
        .map(parse_thinking_level)
        .transpose()?;
    let mode = overrides.and_then(|profile| profile.mode.clone());
    ensure!(
        mode.as_ref().is_none_or(|mode| !mode.trim().is_empty()),
        "runtime.acp.profiles.{}.mode requires a non-empty harness mode",
        binding.profile
    );
    let session_options = holon_acp::harness::SessionOptions {
        model: overrides.and_then(|profile| profile.model.clone()),
        thinking_level,
        mode,
    };
    ensure!(
        session_options
            .model
            .as_ref()
            .is_none_or(|model| !model.trim().is_empty()),
        "runtime.acp.profiles.{}.model requires a non-empty harness model ID",
        binding.profile
    );

    let override_sandbox = overrides
        .and_then(|profile| profile.sandbox.as_deref())
        .map(parse_sandbox_mode)
        .transpose()?;
    let sandbox = resolve_acp_sandbox_mode(
        &binding.profile,
        override_sandbox,
        execution.workspace.access_mode(),
    );

    let host_env = spec.filter_env(process_env);
    let profile_env = overrides
        .and_then(|profile| profile.env.clone())
        .unwrap_or_default();

    let permission_mode =
        AcpPermissionMode::parse(overrides.and_then(|profile| profile.permission_mode.as_deref()))?;
    let interaction_timeout = config.interaction_timeout();
    if interaction_timeout.is_zero() {
        return Err(anyhow!(
            "ACP interaction_timeout_ms must be greater than zero"
        ));
    }
    if let Some(idle_ms) = config.idle_retirement_ms {
        ensure!(
            idle_ms > 0 && idle_ms <= crate::config::MAX_ACP_IDLE_RETIREMENT_MS,
            "ACP idle_retirement_ms must be between 1 and {}",
            crate::config::MAX_ACP_IDLE_RETIREMENT_MS
        );
    }
    let log_file = overrides.and_then(|profile| profile.log_file.clone());
    ensure!(
        log_file.as_ref().is_none_or(|path| !path.trim().is_empty()),
        "runtime.acp.profiles.{}.log_file requires a non-empty log file path",
        binding.profile
    );

    // Telemetry is suppressed by default for profiles that declare the flag.
    let disable_telemetry = config.disable_telemetry(&binding.profile);
    // The permission bypass is open by default for unattended turns, but the
    // bypass flag also auto-approves every harness-side permission request.
    // Interactive approval therefore stays closed unless the profile opens the
    // switch explicitly, and an explicit value always wins. Both switches stay
    // configurable per profile so an operator can restore upstream behaviour.
    let (dangerously_skip_permissions, permission_bypass_source) =
        match config.permission_bypass_override(&binding.profile) {
            Some(value) => (value, AcpPermissionBypassSource::Config),
            None if permission_mode.is_interactive() => {
                (false, AcpPermissionBypassSource::InteractiveDefault)
            }
            None => (true, AcpPermissionBypassSource::ProfileDefault),
        };

    Ok(ResolvedProfile {
        spec,
        role,
        session_options,
        host_env,
        profile_env,
        sandbox,
        permission_mode,
        interaction_timeout,
        disable_telemetry,
        log_file,
        dangerously_skip_permissions,
        permission_bypass_source,
    })
}

/// Resolve the effective ACP sandbox mode from profile policy and current
/// workspace access grants.
///
/// Missing access proof (`None`) never defaults to write or `FullAccess`.
/// A read-only or unauthorized workspace cannot be elevated to `WorkspaceWrite`
/// (or to `FullAccess` on non-antigravity profiles) by profile sandbox config.
/// Antigravity's `--sandbox` only restricts terminal commands and blocks
/// Holon's local control socket (`holon.sock`) and loopback callbacks, so
/// `antigravity` keeps `--sandbox` opt-in by default while `AcpPermissionGate`
/// enforces workspace access ceilings.
pub(super) fn resolve_acp_sandbox_mode(
    profile_name: &str,
    override_sandbox: Option<SandboxMode>,
    access_mode: Option<crate::system::WorkspaceAccessMode>,
) -> SandboxMode {
    let effective = crate::system::WorkspaceEffectiveAccess::from_access_mode(access_mode);
    match override_sandbox {
        Some(SandboxMode::ReadOnly) => SandboxMode::ReadOnly,
        Some(SandboxMode::WorkspaceWrite) => {
            if effective.allows_write() {
                SandboxMode::WorkspaceWrite
            } else {
                SandboxMode::ReadOnly
            }
        }
        Some(SandboxMode::FullAccess) => {
            if profile_name == holon_acp::antigravity::NAME || effective.allows_write() {
                SandboxMode::FullAccess
            } else {
                SandboxMode::ReadOnly
            }
        }
        None => {
            if profile_name == holon_acp::antigravity::NAME {
                SandboxMode::FullAccess
            } else if effective.allows_write() {
                SandboxMode::WorkspaceWrite
            } else {
                SandboxMode::ReadOnly
            }
        }
    }
}

/// Effective workspace access enforced by ACP launch and resume after applying
/// the resolved sandbox ceiling. A read-only sandbox stays read-only even when
/// the bound workspace carries write intent.
pub(super) fn effective_acp_workspace_access(
    execution: &EffectiveExecution,
    sandbox: SandboxMode,
) -> crate::system::WorkspaceEffectiveAccess {
    execution
        .workspace
        .effective_access()
        .with_policy_ceiling(sandbox != SandboxMode::ReadOnly)
}

fn parse_sandbox_mode(value: &str) -> Result<SandboxMode> {
    match value {
        "read_only" => Ok(SandboxMode::ReadOnly),
        "workspace_write" => Ok(SandboxMode::WorkspaceWrite),
        "full_access" => Ok(SandboxMode::FullAccess),
        other => Err(anyhow!("unknown ACP sandbox mode `{other}`")),
    }
}

fn parse_thinking_level(value: &str) -> Result<holon_acp::harness::ThinkingLevel> {
    match value {
        "low" => Ok(holon_acp::harness::ThinkingLevel::Low),
        "medium" => Ok(holon_acp::harness::ThinkingLevel::Medium),
        "high" => Ok(holon_acp::harness::ThinkingLevel::High),
        "extra" | "xhigh" => Ok(holon_acp::harness::ThinkingLevel::Extra),
        "max" => Ok(holon_acp::harness::ThinkingLevel::Max),
        other => Err(anyhow!("unknown ACP thinking_level `{other}`")),
    }
}

/// The host environment the harness allowlist is applied to.
fn current_process_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// Merge allowlisted host env and explicit profile overrides.
///
/// For agent-scoped ACP harness launches (`strip_host_temp = true`), host temp
/// keys (`TMPDIR`, `TMP`, `TEMP`) are never inherited; explicit profile
/// overrides still win per key, and missing keys receive `<agent_home>/tmp`.
fn merge_profile_env(
    host_env: &BTreeMap<String, String>,
    profile_env: &BTreeMap<String, String>,
    strip_host_temp: bool,
    windows: bool,
) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = host_env
        .iter()
        .filter(|(name, _)| {
            if strip_host_temp && crate::private_temp_dir::is_temp_env_key(name) {
                return false;
            }
            !profile_env.keys().any(|override_key| {
                if windows {
                    override_key.eq_ignore_ascii_case(name)
                } else {
                    override_key == *name
                }
            })
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    merged.extend(
        profile_env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    merged
}

/// Base system variables a cleared Windows environment still needs.
///
/// The harness runs with `ProcessEnvPolicy::Exclusive`, so on Windows the
/// allowlisted profile environment alone would miss variables every child
/// process startup path relies on (`CreateProcess` semantics keep a few keys
/// required for system paths and shell resolution).
/// `PATH` is included because Windows commonly spells it `Path`, which
/// case-sensitive allowlist matching drops; without it the harness loses
/// executable lookup paths.
#[cfg(windows)]
const WINDOWS_SYSTEM_ENV: &[&str] = &[
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "PATH",
];

/// Non-sensitive Holon identity and control-plane deployment environment
/// injected into an ACP harness process on top of `ProcessEnvPolicy::Exclusive` (#5267).
///
/// All values come strictly from the current agent, current turn authority, and
/// runtime deployment config — never inherited from host `HOLON_*` variables.
/// Secrets (`HOLON_CONTROL_TOKEN`, `HOLON_CONTROL_AUTH_MODE`) and per-turn
/// provenance (`HOLON_CALLER_SOURCE_*`) are never included.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AcpControlEnv {
    agent_id: String,
    agent_home: PathBuf,
    authority_class: crate::types::AuthorityClass,
    external_trigger_url: Option<String>,
    deployment_env: Vec<(String, String)>,
}

fn is_holon_env_key(key: &str) -> bool {
    key.as_bytes()
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"HOLON_"))
}

fn is_allowed_acp_deployment_env_key(key: &str) -> bool {
    matches!(key, "HOLON_HOME" | "HOLON_SOCKET_PATH" | "HOLON_HTTP_ADDR")
}

impl AcpControlEnv {
    fn to_env_pairs(&self) -> Result<Vec<(String, String)>> {
        let authority_class = serde_json::to_string(&self.authority_class)?
            .trim_matches('"')
            .to_string();
        let mut pairs = Vec::with_capacity(7 + self.deployment_env.len());
        pairs.push(("HOLON_RUNTIME".to_string(), "1".to_string()));
        for (key, value) in &self.deployment_env {
            if is_allowed_acp_deployment_env_key(key) && !value.trim().is_empty() {
                pairs.push((key.clone(), value.clone()));
            }
        }
        pairs.push(("HOLON_AGENT_ID".to_string(), self.agent_id.clone()));
        pairs.push((
            "HOLON_AGENT_HOME".to_string(),
            self.agent_home.to_string_lossy().into_owned(),
        ));
        pairs.push((
            crate::types::HOLON_CALLER_AGENT_ID_ENV.to_string(),
            self.agent_id.clone(),
        ));
        pairs.push((
            crate::types::HOLON_CALLER_AUTHORITY_CLASS_ENV.to_string(),
            authority_class,
        ));
        if let Some(trigger_url) = self.external_trigger_url.as_ref() {
            pairs.push((
                "HOLON_EXTERNAL_TRIGGER_URL".to_string(),
                trigger_url.clone(),
            ));
        }
        Ok(pairs)
    }
}

/// The final environment the harness process is launched with.
///
/// The result replaces the host environment entirely; any stray `HOLON_*`
/// entries from profile overrides are stripped before the runtime injects the
/// exact non-sensitive control-plane identity for this agent and turn. Host
/// temporary-directory variables are not inherited: explicit profile overrides
/// take precedence per key, and missing platform temp keys receive the safely
/// prepared `<agent_home>/tmp` directory (#5515). On Windows, base system
/// variables required by `CreateProcess` are preserved.
fn harness_launch_env(
    host_env: &BTreeMap<String, String>,
    profile_env: &BTreeMap<String, String>,
    control_env: &AcpControlEnv,
) -> Result<Vec<(String, String)>> {
    harness_launch_env_for_platform(host_env, profile_env, control_env, cfg!(windows))
}

fn harness_launch_env_for_platform(
    host_env: &BTreeMap<String, String>,
    profile_env: &BTreeMap<String, String>,
    control_env: &AcpControlEnv,
    windows: bool,
) -> Result<Vec<(String, String)>> {
    let mut env = merge_profile_env(host_env, profile_env, true, windows);
    env.retain(|(name, _)| !is_holon_env_key(name));
    env.extend(control_env.to_env_pairs()?);
    crate::private_temp_dir::inject_agent_temp_env_for_platform(
        &control_env.agent_home,
        &mut env,
        windows,
    )
    .context("failed to prepare agent temp directory for ACP harness")?;
    #[cfg(windows)]
    {
        for key in WINDOWS_SYSTEM_ENV {
            // Windows environment names are case-insensitive: a profile
            // override spelled differently still counts as present, so the
            // appended host entry cannot overwrite it.
            if env.iter().any(|(name, _)| name.eq_ignore_ascii_case(key)) {
                continue;
            }
            if let Ok(value) = std::env::var(key) {
                env.push((key.to_string(), value));
            }
        }
    }
    Ok(env)
}

/// Prompt text handed to the harness for one delegated turn.
///
/// The handoff carries task-level content only. Holon framing, tool
/// descriptions, and workspace `AGENTS.md` never travel to the harness.
fn handoff_prompt(prompt: &str, role: Option<&str>) -> String {
    match role {
        Some(role) if !role.trim().is_empty() => {
            format!("{}\n\nRole expectations:\n{}", prompt.trim(), role.trim())
        }
        _ => prompt.trim().to_string(),
    }
}

/// Runtime handle for a live ACP session that can still be cancelled.
struct AcpSessionControl {
    cancel: CancelHandle,
    process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
}

impl AcpSessionControl {
    /// Cancel the session, then escalate to a graceful and forced stop.
    ///
    /// The escalation never claims the group is empty: the proof comes from
    /// the registered process-group probe.
    async fn cancel_and_reap(&self) {
        let _ = self.cancel.cancel().await;
        reap_process(&self.process, self.group.as_ref()).await;
    }
}

fn process_group_is_empty(group: Option<&Arc<dyn RegisteredProcessGroupProbe>>) -> bool {
    group.is_some_and(|group| group.observe() == RegisteredProcessGroupQuiescence::Empty)
}

async fn reap_process(
    process: &Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    group: Option<&Arc<dyn RegisteredProcessGroupProbe>>,
) {
    let _ = process.lock().await.try_status().await;
    if process_group_is_empty(group) {
        return;
    }
    {
        let mut process = process.lock().await;
        let _ = process.stop(StopSignal::Graceful).await;
    }
    let graceful_deadline = tokio::time::Instant::now() + GRACEFUL_STOP_TIMEOUT;
    while tokio::time::Instant::now() < graceful_deadline {
        let _ = process.lock().await.try_status().await;
        if process_group_is_empty(group) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    {
        let mut process = process.lock().await;
        let _ = process.stop(StopSignal::Force).await;
    }
    let deadline = tokio::time::Instant::now() + PROCESS_GROUP_QUIESCENCE_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        let _ = process.lock().await.try_status().await;
        if process_group_is_empty(group) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Build the launch command and environment for one harness process.
fn launch_request(
    profile: &ResolvedProfile,
    execution: &EffectiveExecution,
) -> Result<(LaunchRequest, Vec<(String, String)>)> {
    let root = execution.workspace.execution_root().to_path_buf();
    let additional_directories = execution
        .attached_workspaces
        .iter()
        .map(|(_, path)| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let request = LaunchRequest {
        workspace_dir: root.to_string_lossy().into_owned(),
        additional_directories,
        sandbox: profile.sandbox,
        // `--agent` may only reference a pre-existing named agent. The runtime
        // never materializes a temporary `agent.md` inside a managed worktree.
        agent: None,
        log_file: profile.log_file.clone(),
        disable_telemetry: profile.disable_telemetry,
        dangerously_skip_permissions: profile.dangerously_skip_permissions,
    };
    Ok((
        request,
        merge_profile_env(
            &profile.host_env,
            &profile.profile_env,
            false,
            cfg!(windows),
        ),
    ))
}

/// Whether a launch argument asks the harness to stop gating its own tool
/// permission requests.
fn is_permission_bypass_arg(arg: &str) -> bool {
    arg.contains("dangerously-skip-permissions") || arg.contains("yolo")
}

/// Keep the harness permission gate static unless the profile explicitly
/// declares the bypass flag and the configuration opens it.
///
/// The gate is deliberately argument-level rather than a silent pass: a bypass
/// injected through `acp.profiles.<name>.args` still fails closed when the
/// per-profile switch is off, and the launched flag must be the profile-owned
/// one so the decision stays attributable.
fn ensure_permission_gate_preserved(
    launch: &holon_acp::harness::LaunchCommand,
    profile: &ResolvedProfile,
) -> Result<()> {
    let declared = profile.spec.dangerously_skip_permissions_arg.as_deref();
    for arg in &launch.args {
        if !is_permission_bypass_arg(arg) {
            continue;
        }
        ensure!(
            profile.dangerously_skip_permissions && declared == Some(arg.as_str()),
            "ACP harness `{}` may disable its permission gate only through the profile-declared flag `{}` \
             with `acp.profiles.{}.dangerously_skip_permissions = true`",
            profile.spec.name,
            declared.unwrap_or("<none>"),
            profile.spec.name,
        );
    }
    Ok(())
}

/// Convert one ACP client error into the runtime error surface.
///
/// An authentication failure is an operator-actionable state, not a generic
/// ACP failure: it names the harness that needs credentials, lists the auth
/// methods the peer advertised, and carries the harness' own recovery hint.
/// Provider credential wording never applies here.
fn acp_client_error(harness: &str, operation: &'static str, error: AcpError) -> anyhow::Error {
    acp_client_error_with_stderr(harness, operation, error, None)
}

/// Keep the trailing portion of sanitized stderr lines inside the 512-char
/// `sanitize_runtime_error_text` operator-message budget while leaving room for
/// the operation and harness prefix.
const ACP_STDERR_OPERATOR_MAX_CHARS: usize = 360;

fn format_stderr_tail_for_operator(tail: &str) -> Option<String> {
    let lines: Vec<String> = tail
        .lines()
        .map(holon_domain::sanitize_runtime_error_text)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join(" | ");
    let char_count = joined.chars().count();
    if char_count <= ACP_STDERR_OPERATOR_MAX_CHARS {
        return Some(joined);
    }
    let skip = char_count.saturating_sub(ACP_STDERR_OPERATOR_MAX_CHARS.saturating_sub(1));
    let mut bounded = String::with_capacity(ACP_STDERR_OPERATOR_MAX_CHARS + 4);
    bounded.push('…');
    bounded.extend(joined.chars().skip(skip));
    Some(bounded)
}

fn acp_client_error_with_stderr(
    harness: &str,
    operation: &'static str,
    error: AcpError,
    stderr_tail: Option<String>,
) -> anyhow::Error {
    if error.is_authentication_required() {
        return acp_authentication_error(harness, operation, &error).into();
    }
    match stderr_tail
        .as_deref()
        .and_then(format_stderr_tail_for_operator)
    {
        Some(inline) => {
            tracing::warn!(
                harness,
                operation,
                stderr_tail = %inline,
                error = %error,
                "ACP harness operation failed"
            );
            anyhow!(error).context(format!(
                "{operation} (ACP harness `{harness}` stderr tail: {inline})"
            ))
        }
        None => anyhow!(error).context(operation),
    }
}

fn acp_session_error(
    profile: &ResolvedProfile,
    operation: &'static str,
    error: AcpError,
    stderr_tail: Option<String>,
) -> anyhow::Error {
    let hint = error.to_string();
    let error = acp_client_error_with_stderr(&profile.spec.name, operation, error, stderr_tail);
    match &profile.session_options.model {
        Some(model) => error.context(format!(
            "{operation}: ACP harness `{}` could not establish model `{model}`: {hint}",
            profile.spec.name
        )),
        None => error,
    }
}

/// Structured `auth_error` for a harness that rejected Holon as unauthenticated.
fn acp_authentication_error(
    harness: &str,
    operation: &'static str,
    error: &AcpError,
) -> crate::runtime_error::RuntimeError {
    use crate::runtime_error::{RuntimeError, RuntimeErrorDomain};

    let (message, auth_methods) = match error {
        AcpError::AuthenticationRequired {
            message,
            auth_methods,
        } => (message.as_str(), auth_methods.as_slice()),
        _ => ("authentication required", &[][..]),
    };
    let methods = if auth_methods.is_empty() {
        "no auth method advertised".to_string()
    } else {
        format!("auth methods: {}", auth_methods.join(", "))
    };
    let mut operator_message = format!(
        "ACP harness `{harness}` requires authentication: {} ({methods})",
        message.trim()
    );
    if let Some(hint) = error.recovery_hint() {
        operator_message.push_str("; ");
        operator_message.push_str(hint);
    }
    let runtime_error =
        RuntimeError::new(RuntimeErrorDomain::Runtime, "auth_error", operator_message)
            .with_safe_context("stage", "acp_authentication")
            // The stage alone cannot tell `initialize` from `session/new`; keep
            // the failing operation so the handshake step stays diagnosable.
            .with_safe_context("operation", operation);
    match error.recovery_hint() {
        Some(hint) => runtime_error.with_recovery_hint(hint),
        None => runtime_error,
    }
}

/// Session metadata that never enters the model prompt.
fn session_meta(profile: &ResolvedProfile) -> Map<String, Value> {
    profile.spec.session_meta(&profile.session_options)
}

/// Whether the peer declared append-safe system-prompt support.
fn supports_system_prompt(handshake: &holon_acp::Handshake) -> bool {
    handshake
        .agent_capabilities
        .session_capabilities
        .supports_system_prompt_append()
}

/// The role text delivered through the negotiated persona channel.
fn negotiated_role(profile: &ResolvedProfile, handshake: &holon_acp::Handshake) -> Option<String> {
    if !supports_system_prompt(handshake) {
        return None;
    }
    profile.role.clone()
}

/// Spawn the harness process and bridge its stdio to the ACP client.
async fn spawn_harness(
    runtime: &super::RuntimeHandle,
    profile: &ResolvedProfile,
    execution: &EffectiveExecution,
    gate: Arc<AcpPermissionGate>,
    control_env: &AcpControlEnv,
) -> Result<SpawnedHarness> {
    let (request, _probe_env) = launch_request(profile, execution)?;
    let launch = profile.spec.build_launch(&request);
    ensure_permission_gate_preserved(&launch, profile)?;
    let env = harness_launch_env(&profile.host_env, &profile.profile_env, control_env)?;

    #[cfg(test)]
    if let Some(harness) = runtime.test_acp_harness(gate.clone(), env.clone()).await {
        return Ok(harness);
    }

    // The client may only activate a credential the harness process received.
    let harness_auth_env = env.clone();
    let system = runtime.system();
    let scope = super::resident_input_evidence::InputEvidenceScope {
        agent_id: runtime.inner.mutation_owner.agent_id().to_owned(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    let responsibility = super::command_task::OriginalManagedProcess::before_spawn(&scope)?;
    runtime
        .inner
        .control_cancellations
        .retain_managed_process(responsibility.clone())?;

    let mut process = system
        .spawn(
            execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: launch.program.clone(),
                    args: launch.args.iter().map(OsString::from).collect(),
                },
                cwd: Some(execution.workspace.execution_root().to_path_buf()),
                env,
                env_policy: ProcessEnvPolicy::Exclusive,
                stdin: StdioSpec::Piped,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .map_err(|error| {
            responsibility.record_not_started();
            error
        })?;
    responsibility.attach_original_handle(process.as_ref())?;
    let group = process.registered_group_probe();
    let stdout = process
        .take_stdout()
        .ok_or_else(|| anyhow!("ACP harness stdout is not available"))?;
    let stdin = process
        .take_stdin()
        .ok_or_else(|| anyhow!("ACP harness stdin is not available"))?;
    let stderr_tail = BoundedStderrTail::default();
    if let Some(stderr) = process.take_stderr() {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buffer = [0u8; 1024];
            loop {
                match tokio::io::AsyncReadExt::read(&mut stderr, &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => tail.push(&buffer[..read]),
                }
            }
            tail.mark_eof();
        });
    } else {
        stderr_tail.mark_eof();
    }
    let process = Arc::new(tokio::sync::Mutex::new(process));
    let client = Arc::new(
        AcpClient::from_split(stdout, stdin, gate as Arc<dyn AcpClientHandler>)
            .with_harness_env(harness_auth_env),
    );
    Ok(SpawnedHarness {
        client,
        process,
        group,
        stderr_tail,
    })
}

struct AcpProbeClientHandler;

#[async_trait::async_trait]
impl AcpClientHandler for AcpProbeClientHandler {
    async fn request_permission(&self, _request: PermissionRequest) -> PermissionOutcome {
        PermissionOutcome::Cancelled
    }

    async fn create_elicitation(
        &self,
        _request: ElicitationRequest,
    ) -> Result<holon_acp::ElicitationResponse, holon_acp::AcpError> {
        Err(holon_acp::AcpError::UnsupportedCapability {
            capability: "elicitation".to_string(),
        })
    }
}

/// Probe an ACP harness profile in an isolated, read-only child process to
/// discover its advertised model choices without activating the target agent
/// or mutating its session state.
pub(crate) async fn probe_acp_profile_models(
    config: &crate::config::AcpConfigFile,
    binding: &AcpDriverBinding,
    execution: &EffectiveExecution,
    cancel: tokio_util::sync::CancellationToken,
    timeout: Duration,
) -> Result<super::acp_model::AcpModelProbeObservation> {
    let mut profile = resolve_profile(config, binding, execution)?;
    // Probe is strictly read-only and never executes prompts or tools.
    profile.dangerously_skip_permissions = false;
    profile.permission_mode = AcpPermissionMode::Unattended;
    profile.role = None;
    profile.session_options = holon_acp::harness::SessionOptions::default();

    let execution_root = execution.workspace.execution_root();
    let probe_cwd = if execution_root.is_dir() {
        execution_root.to_path_buf()
    } else {
        std::env::temp_dir()
    };

    let (mut request, mut env) = launch_request(&profile, execution)?;
    request.workspace_dir = probe_cwd.to_string_lossy().into_owned();
    let launch = profile.spec.build_launch(&request);
    ensure_permission_gate_preserved(&launch, &profile)?;
    env.retain(|(name, _)| !is_holon_env_key(name));
    #[cfg(windows)]
    {
        for key in WINDOWS_SYSTEM_ENV {
            if env.iter().any(|(name, _)| name.eq_ignore_ascii_case(key)) {
                continue;
            }
            if let Ok(value) = std::env::var(key) {
                env.push((key.to_string(), value));
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(anyhow!("ACP model refresh cancelled"));
    }

    let harness_auth_env = env.clone();
    let system = crate::system::LocalSystem::new();
    let mut process = system
        .spawn(
            execution,
            ProcessRequest {
                program: ProgramInvocation::Argv {
                    program: launch.program.clone(),
                    args: launch.args.iter().map(OsString::from).collect(),
                },
                cwd: Some(probe_cwd.clone()),
                env,
                env_policy: ProcessEnvPolicy::Exclusive,
                stdin: StdioSpec::Piped,
                tty: false,
                capture: CaptureSpec::BOTH,
                timeout: None,
                purpose: ProcessPurpose::CommandTask,
            },
        )
        .await
        .map_err(|error| anyhow!("failed to spawn ACP probe `{}`: {error:#}", launch.program))?;
    let group = process.registered_group_probe();
    let stdout = match process.take_stdout() {
        Some(stdout) => stdout,
        None => {
            let process = Arc::new(tokio::sync::Mutex::new(process));
            reap_process(&process, group.as_ref()).await;
            return Err(anyhow!("ACP probe harness stdout is not available"));
        }
    };
    let stdin = match process.take_stdin() {
        Some(stdin) => stdin,
        None => {
            let process = Arc::new(tokio::sync::Mutex::new(process));
            reap_process(&process, group.as_ref()).await;
            return Err(anyhow!("ACP probe harness stdin is not available"));
        }
    };
    let stderr_tail = BoundedStderrTail::default();
    if let Some(stderr) = process.take_stderr() {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buffer = [0u8; 1024];
            loop {
                match tokio::io::AsyncReadExt::read(&mut stderr, &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => tail.push(&buffer[..read]),
                }
            }
            tail.mark_eof();
        });
    } else {
        stderr_tail.mark_eof();
    }
    let process = Arc::new(tokio::sync::Mutex::new(process));
    let client = Arc::new(
        AcpClient::from_split(
            stdout,
            stdin,
            Arc::new(AcpProbeClientHandler) as Arc<dyn AcpClientHandler>,
        )
        .with_harness_env(harness_auth_env),
    );

    let probe_result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(anyhow!("ACP model refresh cancelled")),
        outcome = tokio::time::timeout(timeout, async {
            let handshake = client
                .initialize(InitializeParams::new(ClientCapabilities::default()))
                .await
                .map_err(|error| {
                    acp_session_error(
                        &profile,
                        "ACP handshake failed",
                        error,
                        stderr_tail.snapshot(),
                    )
                })?;
            let mut new_params = session_new_params(execution, &profile, &handshake);
            new_params.cwd = probe_cwd.to_string_lossy().into_owned();
            let mut session = client.new_session(new_params).await.map_err(|error| {
                acp_session_error(
                    &profile,
                    "ACP session creation failed",
                    error,
                    stderr_tail.snapshot(),
                )
            })?;
            let models: Vec<holon_domain::AcpModelChoice> = session
                .model_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpModelChoice {
                    id: choice.id,
                    name: choice.name,
                })
                .collect();
            let initial_model = session.current_model_id().map(str::to_owned);
            let thinking_choices: Vec<holon_domain::AcpThinkingChoice> = session
                .thinking_level_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpThinkingChoice {
                    value: choice.value,
                    name: choice.name,
                })
                .collect();
            let current_thinking_level = session.current_thinking_level().map(str::to_owned);
            let has_thinking_advertisement = session.has_thinking_level_advertisement();
            let mut by_model = std::collections::BTreeMap::new();
            if has_thinking_advertisement {
                if let Some(model_id) = initial_model.as_deref() {
                    by_model.insert(
                        model_id.to_owned(),
                        super::acp_model_cache::CachedModelThinkingEntry {
                            choices: thinking_choices.clone(),
                            default_level: current_thinking_level.clone(),
                        },
                    );
                }
                // Enumerate per-model thinking capabilities in the same read-only
                // probe session so the UI never borrows one model's thinking tiers
                // for another (e.g. Neon's `xhigh` on Carbon or Orchestrator).
                const MAX_PROBE_MODEL_ENUMERATION: usize = 32;
                if session.model_config_id().is_some() && models.len() > 1 {
                    for model in models
                        .iter()
                        .filter(|m| Some(m.id.as_str()) != initial_model.as_deref())
                        .take(MAX_PROBE_MODEL_ENUMERATION)
                    {
                        match client.select_session_model(&mut session, &model.id).await {
                            Ok(_) => {
                                if session.has_thinking_level_advertisement() {
                                    let model_choices = session
                                        .thinking_level_choices()
                                        .into_iter()
                                        .map(|choice| holon_domain::AcpThinkingChoice {
                                            value: choice.value,
                                            name: choice.name,
                                        })
                                        .collect();
                                    let model_default =
                                        session.current_thinking_level().map(str::to_owned);
                                    by_model.insert(
                                        model.id.clone(),
                                        super::acp_model_cache::CachedModelThinkingEntry {
                                            choices: model_choices,
                                            default_level: model_default,
                                        },
                                    );
                                }
                            }
                            Err(error) => {
                                let msg = error.to_string();
                                tracing::debug!(
                                    profile = %profile.spec.name,
                                    model = %model.id,
                                    error = %msg,
                                    "ACP probe skipped per-model thinking enumeration"
                                );
                                if msg.contains("-32601") {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let observation = if !models.is_empty()
                || session.has_model_advertisement()
                || !thinking_choices.is_empty()
                || has_thinking_advertisement
            {
                super::acp_model::AcpModelProbeObservation::Advertised(
                    super::acp_model::AcpProbeChoices {
                        models,
                        current_model: initial_model,
                        thinking_choices,
                        current_thinking_level,
                        by_model,
                        has_thinking_advertisement,
                    },
                )
            } else {
                super::acp_model::AcpModelProbeObservation::NotAdvertised
            };
            Ok::<_, anyhow::Error>(observation)
        }) => match outcome {
            Ok(inner) => inner,
            Err(_) => Err(anyhow!(
                "ACP model refresh timed out after {}ms",
                timeout.as_millis()
            )),
        },
    };
    drop(client);
    reap_process(&process, group.as_ref()).await;
    probe_result
}

/// A harness substituted by a test, standing in for a spawned process.
///
/// The seam keeps the continuation protocol under test without needing a real
/// `agy acp` peer; production builds never compile it.
#[cfg(test)]
pub(crate) struct AcpTestHarness {
    pub(crate) client: Arc<AcpClient>,
    pub(crate) process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    pub(crate) group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
}

#[cfg(test)]
impl From<AcpTestHarness> for SpawnedHarness {
    fn from(harness: AcpTestHarness) -> Self {
        let stderr_tail = BoundedStderrTail::default();
        stderr_tail.mark_eof();
        Self {
            client: harness.client,
            process: harness.process,
            group: harness.group,
            stderr_tail,
        }
    }
}

#[cfg(test)]
pub(crate) type AcpTestHarnessFactory =
    Arc<dyn Fn(Arc<dyn AcpClientHandler>, Vec<(String, String)>) -> AcpTestHarness + Send + Sync>;

/// A resident harness process and its bridged ACP client.
pub(crate) struct AcpResidentSession {
    pub(crate) client: Arc<AcpClient>,
    gate: Arc<AcpPermissionGate>,
    pub(crate) process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    pub(crate) group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
    pub(crate) session_id: String,
    pub(crate) profile: String,
    pub(crate) bound_execution_root: String,
    pub(crate) bound_additional_dirs: Vec<String>,
    /// Permission posture the resident connection was opened with. The ACP
    /// handler is bound at connect time, so a reuse must re-check it instead of
    /// inheriting a gate from an earlier, more permissive execution profile.
    bound_access: crate::system::WorkspaceEffectiveAccess,
    bound_writable: bool,
    bound_process_execution_exposed: bool,
    bound_interactive: bool,
    /// Launch switches the resident connection was opened with. Config can be
    /// hot-reloaded while the process keeps running, so reuse must re-check
    /// them instead of trusting a launch decision the process no longer has.
    bound_disable_telemetry: bool,
    bound_dangerously_skip_permissions: bool,
    bound_thinking_level: Option<holon_acp::harness::ThinkingLevel>,
    bound_mode: Option<String>,
    prompt_capabilities: holon_acp::protocol::PromptCapabilities,
    bound_sandbox: SandboxMode,
    bound_log_file: Option<String>,
    /// Controlled Holon identity and trigger URL bound into the resident
    /// process environment; changes to authority class or default trigger URL
    /// force a rebuild before the next turn.
    bound_control_env: AcpControlEnv,
    /// Profile cache key for persisting observed model choices across restarts
    /// and idle retirement (#5366).
    bound_cache_key: Option<super::acp_model::AcpModelCacheKey>,
    stderr_tail: BoundedStderrTail,
    model_info: holon_acp::SessionInfo,
    accepted_model: Option<String>,
    model_attempt: Option<super::acp_model::ModelAttempt>,
    harness_default_thinking_level: Option<String>,
    session_thinking_modified: bool,
    thinking_attempt: Option<super::acp_model::ThinkingAttempt>,
    pub(crate) last_used: tokio::time::Instant,
}

enum AcpIdleRetirementStep {
    Stop,
    Sleep(Duration),
    Retire(Box<AcpResidentSession>),
}

/// Whether a resident harness process is still running.
async fn acp_resident_is_alive(session: &AcpResidentSession) -> bool {
    let mut process = session.process.lock().await;
    matches!(process.try_status().await, Ok(None))
}

/// A spawned harness process and its bridged ACP client.
struct SpawnedHarness {
    client: Arc<AcpClient>,
    process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>>,
    group: Option<Arc<dyn RegisteredProcessGroupProbe>>,
    stderr_tail: BoundedStderrTail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AcpSessionRotation {
    previous_session_id: String,
    reason: &'static str,
}

struct AcpSessionAcquire {
    session: AcpResidentSession,
    new_session: bool,
    rotation: Option<AcpSessionRotation>,
    prompt_role: Option<String>,
}

fn execution_binding(execution: &EffectiveExecution) -> (String, Vec<String>) {
    let root = execution
        .workspace
        .execution_root_id()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            execution
                .workspace
                .execution_root()
                .to_string_lossy()
                .into_owned()
        });
    let additional_dirs = execution
        .attached_workspaces
        .iter()
        .map(|(_, path)| path.to_string_lossy().into_owned())
        .collect();
    (root, additional_dirs)
}

fn binding_matches(
    profile: &str,
    bound_execution_root: &str,
    bound_additional_dirs: &[String],
    expected_profile: &str,
    expected_execution_root: &str,
    expected_additional_dirs: &[String],
) -> bool {
    profile == expected_profile
        && bound_execution_root == expected_execution_root
        && bound_additional_dirs == expected_additional_dirs
}

/// Persisted sessions may record a raw filesystem execution root path before a
/// restart synthesizes a canonical `execution_root_id` (e.g.
/// `canonical_root:agent_home:<agent_id>`) for the exact same physical directory.
/// Accept that raw-path-to-canonical-id equivalence so restart continuity does
/// not spuriously drop a resumable ACP session, while still rotating whenever
/// the physical root, worktree, profile, or attached directories change.
fn persisted_binding_matches(
    persisted: &crate::types::AcpSessionState,
    expected_profile: &str,
    expected_execution_root: &str,
    expected_execution_root_path: &str,
    expected_additional_dirs: &[String],
) -> bool {
    persisted.acp_profile == expected_profile
        && persisted.bound_additional_dirs == expected_additional_dirs
        && (persisted.bound_execution_root == expected_execution_root
            || persisted.bound_execution_root == expected_execution_root_path)
}

fn session_resume_params(
    session_id: &str,
    execution: &EffectiveExecution,
    profile: &ResolvedProfile,
) -> SessionResumeParams {
    let mut params = SessionResumeParams::new(session_id);
    params.cwd = Some(
        execution
            .workspace
            .execution_root()
            .to_string_lossy()
            .into_owned(),
    );
    params.additional_directories = execution_binding(execution).1;
    params.meta = Some(session_meta(profile));
    params
}

fn session_load_params(
    session_id: &str,
    execution: &EffectiveExecution,
    profile: &ResolvedProfile,
) -> SessionLoadParams {
    let mut params = SessionLoadParams::new(session_id);
    params.cwd = Some(
        execution
            .workspace
            .execution_root()
            .to_string_lossy()
            .into_owned(),
    );
    params.additional_directories = execution_binding(execution).1;
    params.meta = Some(session_meta(profile));
    params
}

fn session_new_params(
    execution: &EffectiveExecution,
    profile: &ResolvedProfile,
    handshake: &holon_acp::Handshake,
) -> SessionNewParams {
    let mut params = SessionNewParams::new(
        execution
            .workspace
            .execution_root()
            .to_string_lossy()
            .into_owned(),
    );
    params.additional_directories = execution_binding(execution).1;
    params.meta = Some(session_meta(profile));
    params.system_prompt = negotiated_role(profile, handshake);
    params
}

fn bounded_recovery_summary_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(2048).collect())
    }
}

pub(crate) fn bounded_recovery_summary(state: &crate::types::AgentState) -> Option<String> {
    state
        .last_turn_terminal
        .as_ref()
        .and_then(|terminal| terminal.last_assistant_message.as_deref())
        .and_then(bounded_recovery_summary_text)
}

const ACP_INLINE_IMAGE_MAX_BYTES: u64 = 5 * 1024 * 1024;
const ACP_INLINE_IMAGE_TOTAL_MAX_BYTES: u64 = 15 * 1024 * 1024;

fn allowed_acp_image_mime_type(raw: Option<&str>) -> Option<&'static str> {
    let media_type = raw?
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match media_type.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

/// Resolve an attachment relative path strictly inside `<agent_home>/media/inbox/`.
///
/// Rejects absolute paths, `..` traversal, `.` tricks, non-inbox paths, and
/// symlinks resolving outside `<agent_home>/media/inbox/`.
fn resolve_confined_inbox_attachment(
    agent_home: &std::path::Path,
    relative_path: &str,
) -> Option<std::path::PathBuf> {
    use std::path::Component;

    let rel = std::path::Path::new(relative_path);
    if relative_path.trim().is_empty() || rel.is_absolute() {
        return None;
    }
    let mut components = rel.components();
    let first = components.next()?;
    let second = components.next()?;
    if first != Component::Normal(std::ffi::OsStr::new("media"))
        || second != Component::Normal(std::ffi::OsStr::new("inbox"))
    {
        return None;
    }
    let mut has_leaf = false;
    for component in components {
        match component {
            Component::Normal(_) => has_leaf = true,
            _ => return None,
        }
    }
    if !has_leaf {
        return None;
    }

    let inbox_root = std::fs::canonicalize(agent_home.join("media").join("inbox")).ok()?;
    let candidate = std::fs::canonicalize(agent_home.join(rel)).ok()?;
    if !candidate.starts_with(&inbox_root) || !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

fn attachment_file_uri(path: &std::path::Path) -> String {
    url::Url::from_file_path(path)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}

fn build_acp_prompt_blocks(
    agent_home: &std::path::Path,
    handoff: String,
    attachments: &[super::agent_message_delivery::MaterializedPromptAttachment],
    prompt_capabilities: &holon_acp::protocol::PromptCapabilities,
    max_image_bytes: u64,
    max_total_image_bytes: u64,
) -> Vec<ContentBlock> {
    use base64::Engine as _;

    let mut blocks = vec![ContentBlock::text(handoff)];
    let mut inline_bytes_used: u64 = 0;

    for attachment in attachments {
        let Some(resolved) =
            resolve_confined_inbox_attachment(agent_home, &attachment.relative_path)
        else {
            continue;
        };

        if attachment.kind == "image" && prompt_capabilities.image {
            if let Some(mime_type) = allowed_acp_image_mime_type(attachment.media_type.as_deref()) {
                let within_metadata_limit = std::fs::metadata(&resolved)
                    .ok()
                    .map(|meta| meta.len())
                    .is_some_and(|len| {
                        len <= max_image_bytes
                            && inline_bytes_used.saturating_add(len) <= max_total_image_bytes
                    });
                if within_metadata_limit {
                    if let Ok(bytes) = std::fs::read(&resolved) {
                        let byte_len = bytes.len() as u64;
                        if byte_len <= max_image_bytes
                            && inline_bytes_used.saturating_add(byte_len) <= max_total_image_bytes
                        {
                            inline_bytes_used = inline_bytes_used.saturating_add(byte_len);
                            blocks.push(ContentBlock::Image {
                                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                                mime_type: mime_type.to_string(),
                            });
                            continue;
                        }
                    }
                }
            }
        }

        let name = attachment
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                resolved
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            });
        blocks.push(ContentBlock::ResourceLink {
            uri: attachment_file_uri(&resolved),
            name,
        });
    }

    blocks
}

fn recovery_handoff_prompt(
    prompt: &str,
    role: Option<&str>,
    rotation: Option<&AcpSessionRotation>,
    summary: Option<&str>,
) -> String {
    let mut handoff = String::new();
    if let Some(rotation) = rotation {
        handoff.push_str(&format!(
            "ACP session rotated from `{}` (reason: {}). Prior in-session model context is not loaded; run `holon transcript --limit 20` if you need earlier conversation history.\n\n",
            rotation.previous_session_id, rotation.reason
        ));
    }
    if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
        handoff.push_str("Bounded handoff from the previous ACP session:\n");
        handoff.push_str(summary);
        handoff.push_str("\n\n");
    }
    handoff.push_str(&handoff_prompt(prompt, role));
    handoff
}

#[cfg(test)]
impl super::RuntimeHandle {
    /// Install the harness a test drives instead of spawning a real peer.
    pub(crate) async fn install_acp_test_harness(&self, factory: AcpTestHarnessFactory) {
        *self.inner.acp_test_harness.lock().await = Some(factory);
    }

    /// Swap the ACP config the way a hot config reload would for the next turn.
    pub(crate) fn set_acp_config_for_test(&self, acp: crate::config::AcpConfigFile) {
        let mut snapshot = (**self.inner.config_snapshot.load()).clone();
        snapshot.acp = acp;
        self.inner.config_snapshot.store(Arc::new(snapshot));
    }

    async fn test_acp_harness(
        &self,
        gate: Arc<AcpPermissionGate>,
        env: Vec<(String, String)>,
    ) -> Option<SpawnedHarness> {
        let factory = self.inner.acp_test_harness.lock().await.clone()?;
        Some(factory(gate as Arc<dyn AcpClientHandler>, env).into())
    }
}

impl super::RuntimeHandle {
    /// Record the explicit launch decisions that change harness-side behaviour.
    ///
    /// Suppressing harness telemetry and opening the permission gate are
    /// deliberate departures from the harness defaults. Each turn leaves one
    /// attributable marker (profile, turn, decision source) instead of relying
    /// on argv inspection after the fact.
    async fn record_acp_launch_decision(
        &self,
        agent_id: &str,
        binding: &AcpDriverBinding,
        profile: &ResolvedProfile,
        turn: &AcpTurnMetadata,
    ) -> Result<()> {
        if !profile.dangerously_skip_permissions
            || profile.spec.dangerously_skip_permissions_arg.is_none()
        {
            return Ok(());
        }
        self.append_audit_event(
            "acp_permission_gate_disabled",
            json!({
                "driver": "acp",
                "agent_id": agent_id,
                "acp_profile": binding.profile,
                "turn_id": turn.turn_id,
                "turn_index": turn.turn_index,
                "work_item_id": turn.work_item_id,
                "flag": profile.spec.dangerously_skip_permissions_arg,
                "decision_source": profile.permission_bypass_source.as_str(),
                "permission_mode": profile.permission_mode.as_str(),
                "telemetry_disabled": profile.disable_telemetry,
            }),
        )
        .await
        .context("record ACP launch decision")
    }

    /// Retire a persisted upstream session that can no longer be continued.
    ///
    /// The rotation is recorded before the credential is dropped so the
    /// degraded `session/new` path stays auditable.
    async fn rotate_acp_session_state(
        &self,
        binding: &AcpDriverBinding,
        previous_session_id: &str,
        reason: &str,
    ) -> Result<()> {
        self.append_audit_event(
            "acp_session_rotated",
            json!({
                "driver": "acp",
                "acp_profile": binding.profile,
                "previous_session_id": previous_session_id,
                "reason": reason,
            }),
        )
        .await
        .context("record ACP session rotation")?;
        self.clear_acp_session_state().await
    }

    async fn persist_acp_session_state(
        &self,
        profile: &str,
        session_id: &str,
        bound_execution_root: &str,
        bound_additional_dirs: &[String],
        current_model: Option<String>,
        current_thinking_level: Option<String>,
    ) -> Result<()> {
        let profile = profile.to_string();
        let session_id = session_id.to_string();
        let bound_execution_root = bound_execution_root.to_string();
        let bound_additional_dirs = bound_additional_dirs.to_vec();
        self.update_agent_state(|state| {
            // Resuming the same logical session keeps its grants. A different
            // session id starts with none.
            let existing = state
                .acp_session_state
                .as_ref()
                .filter(|existing| existing.resume_session_id == session_id);
            let session_grants = existing
                .map(|existing| existing.session_grants.clone())
                .unwrap_or_default();
            let current_model = current_model
                .or_else(|| existing.and_then(|session| session.current_model.clone()));
            let current_thinking_level = current_thinking_level
                .or_else(|| existing.and_then(|session| session.current_thinking_level.clone()));
            state.acp_session_state = Some(Box::new(crate::types::AcpSessionState {
                acp_profile: profile,
                resume_session_id: session_id,
                current_model,
                current_thinking_level,
                bound_execution_root,
                bound_additional_dirs,
                session_grants,
            }));
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Persist the session grants recorded during one turn.
    async fn persist_acp_session_grants(
        &self,
        session_id: &str,
        grants: Vec<crate::types::AcpSessionGrant>,
    ) -> Result<()> {
        let session_id = session_id.to_string();
        self.update_agent_state(|state| {
            if let Some(existing) = state.acp_session_state.as_mut() {
                if existing.resume_session_id == session_id {
                    existing.session_grants = grants;
                }
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    async fn clear_acp_session_state(&self) -> Result<()> {
        self.update_agent_state(|state| {
            state.acp_session_state = None;
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Resolve the non-sensitive Holon identity and deployment environment for
    /// one ACP turn using a read-only external-trigger lookup.
    async fn resolve_acp_control_env(
        &self,
        agent_id: &str,
        authority_class: crate::types::AuthorityClass,
    ) -> Result<AcpControlEnv> {
        let (_, trigger) = self.acquire_command_trigger_read(agent_id).await?;
        let deployment_env = self
            .inner
            .config_snapshot
            .load()
            .deployment_env
            .iter()
            .filter(|(key, value)| {
                is_allowed_acp_deployment_env_key(key) && !value.trim().is_empty()
            })
            .cloned()
            .collect();
        Ok(AcpControlEnv {
            agent_id: agent_id.to_owned(),
            agent_home: self.agent_home().to_path_buf(),
            authority_class,
            external_trigger_url: trigger.url,
            deployment_env,
        })
    }

    async fn acquire_acp_session(
        &self,
        profile: &ResolvedProfile,
        binding: &AcpDriverBinding,
        execution: &EffectiveExecution,
        gate: Arc<AcpPermissionGate>,
        control_env: &AcpControlEnv,
        cache_key: Option<super::acp_model::AcpModelCacheKey>,
        has_thinking_request: bool,
    ) -> Result<AcpSessionAcquire> {
        let (bound_execution_root, bound_additional_dirs) = execution_binding(execution);
        if let Some(resident) = self.inner.acp_session.lock().await.take() {
            if binding_matches(
                &resident.profile,
                &resident.bound_execution_root,
                &resident.bound_additional_dirs,
                &binding.profile,
                &bound_execution_root,
                &bound_additional_dirs,
            ) && resident.bound_access == gate.access
                && resident.bound_writable == gate.writable
                && resident.bound_process_execution_exposed == gate.process_execution_exposed
                && resident.bound_interactive == gate.mode.is_interactive()
                && resident.bound_disable_telemetry == profile.disable_telemetry
                && resident.bound_dangerously_skip_permissions
                    == profile.dangerously_skip_permissions
                && if resident.model_info.has_thinking_level_advertisement() {
                    // Modern configOptions harnesses hot-switch thinking_level
                    // in place and reset to the advertised default on clear;
                    // only rebuild if a previous override cannot be reset.
                    has_thinking_request
                        || !resident.session_thinking_modified
                        || resident.harness_default_thinking_level.is_some()
                } else {
                    resident.bound_thinking_level == profile.session_options.thinking_level
                }
                && resident.bound_mode == profile.session_options.mode
                && resident.bound_sandbox == profile.sandbox
                && resident.bound_log_file == profile.log_file
                && resident.bound_control_env == *control_env
                && resident.bound_cache_key == cache_key
                && acp_resident_is_alive(&resident).await
            {
                #[cfg(all(test, holon_lib_test_shard = "a"))]
                observe_session_path(self, SessionPath::ReuseResident);
                return Ok(AcpSessionAcquire {
                    session: *resident,
                    new_session: false,
                    rotation: None,
                    prompt_role: None,
                });
            }
            // The peer is dead or the execution binding/options changed.
            // Rebuild it and try to continue the persisted logical session.
            reap_process(&resident.process, resident.group.as_ref()).await;
        }

        self.clear_live_acp_model();
        let state = self.agent_state().await?;
        let persisted = state.acp_session_state.clone();
        let bound_execution_root_path = execution
            .workspace
            .execution_root()
            .to_string_lossy()
            .into_owned();
        let persisted_matches = persisted.as_ref().is_some_and(|session| {
            persisted_binding_matches(
                session,
                &binding.profile,
                &bound_execution_root,
                &bound_execution_root_path,
                &bound_additional_dirs,
            )
        });
        let mut rotation =
            if let Some(persisted_session) = persisted.as_ref().filter(|_| !persisted_matches) {
                self.rotate_acp_session_state(
                    binding,
                    &persisted_session.resume_session_id,
                    "binding_mismatch",
                )
                .await?;
                Some(AcpSessionRotation {
                    previous_session_id: persisted_session.resume_session_id.clone(),
                    reason: "binding_mismatch",
                })
            } else {
                None
            };

        let spawned = spawn_harness(self, profile, execution, gate.clone(), control_env).await?;
        let SpawnedHarness {
            client,
            process,
            group,
            stderr_tail,
        } = spawned;
        #[cfg(all(test, holon_lib_test_shard = "a"))]
        real_agy_smoke::observe_spawn(self, &process, group.as_ref());
        // Plan and subagents are read-only observation. Elicitation is only
        // advertised when this turn can actually wait for an operator answer.
        let mut capabilities = ClientCapabilities::trimmed()
            .with_plan_observation()
            .with_subagent_observation();
        if gate.mode.is_interactive() {
            capabilities = capabilities.with_elicitation_form();
        }
        let handshake = match client.initialize(InitializeParams::new(capabilities)).await {
            Ok(handshake) => handshake,
            Err(error) => {
                reap_process(&process, group.as_ref()).await;
                let stderr = stderr_tail.snapshot_settled().await;
                return Err(acp_client_error_with_stderr(
                    &profile.spec.name,
                    "ACP initialize failed",
                    error,
                    stderr,
                ));
            }
        };

        #[cfg(all(test, holon_lib_test_shard = "a"))]
        real_agy_smoke::observe_initialize(self, &handshake);

        let mut new_session = !persisted_matches;
        let session = if let Some(persisted) = persisted.filter(|_| persisted_matches) {
            if handshake.supports_resume() {
                #[cfg(all(test, holon_lib_test_shard = "a"))]
                observe_session_path(self, SessionPath::ResumeRequested);
                match client
                    .resume_session(session_resume_params(
                        &persisted.resume_session_id,
                        execution,
                        profile,
                    ))
                    .await
                {
                    Ok(session) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::ResumeSucceeded);
                        session
                    }
                    Err(AcpError::SessionNotFound { .. }) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::NewAfterResumeNotFound);
                        rotation = Some(AcpSessionRotation {
                            previous_session_id: persisted.resume_session_id.clone(),
                            reason: "resume_session_not_found",
                        });
                        new_session = true;
                        self.rotate_acp_session_state(
                            binding,
                            &persisted.resume_session_id,
                            "resume_session_not_found",
                        )
                        .await?;
                        match client
                            .new_session(session_new_params(execution, profile, &handshake))
                            .await
                        {
                            Ok(session) => session,
                            Err(error) => {
                                reap_process(&process, group.as_ref()).await;
                                let stderr = stderr_tail.snapshot_settled().await;
                                return Err(acp_session_error(
                                    profile,
                                    "ACP session/new failed",
                                    error,
                                    stderr,
                                ));
                            }
                        }
                    }
                    Err(AcpError::UnsupportedByPeer { .. }) if handshake.supports_load() => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::ResumeUnsupportedUseLoad);
                        new_session = false;
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::LoadRequested);
                        match client
                            .load_session(session_load_params(
                                &persisted.resume_session_id,
                                execution,
                                profile,
                            ))
                            .await
                        {
                            Ok(session) => {
                                #[cfg(all(test, holon_lib_test_shard = "a"))]
                                observe_session_path(self, SessionPath::LoadSucceeded);
                                client
                                    .drain_session_updates(&persisted.resume_session_id)
                                    .await;
                                session
                            }
                            Err(AcpError::SessionNotFound { .. }) => {
                                #[cfg(all(test, holon_lib_test_shard = "a"))]
                                observe_session_path(self, SessionPath::NewAfterLoadNotFound);
                                rotation = Some(AcpSessionRotation {
                                    previous_session_id: persisted.resume_session_id.clone(),
                                    reason: "load_session_not_found",
                                });
                                new_session = true;
                                self.rotate_acp_session_state(
                                    binding,
                                    &persisted.resume_session_id,
                                    "load_session_not_found",
                                )
                                .await?;
                                match client
                                    .new_session(session_new_params(execution, profile, &handshake))
                                    .await
                                {
                                    Ok(session) => session,
                                    Err(error) => {
                                        reap_process(&process, group.as_ref()).await;
                                        let stderr = stderr_tail.snapshot_settled().await;
                                        return Err(acp_session_error(
                                            profile,
                                            "ACP session/new failed",
                                            error,
                                            stderr,
                                        ));
                                    }
                                }
                            }
                            Err(error) => {
                                #[cfg(all(test, holon_lib_test_shard = "a"))]
                                observe_session_path(self, SessionPath::LoadFailed);
                                reap_process(&process, group.as_ref()).await;
                                let stderr = stderr_tail.snapshot_settled().await;
                                return Err(acp_session_error(
                                    profile,
                                    "ACP session/load failed",
                                    error,
                                    stderr,
                                ));
                            }
                        }
                    }
                    Err(error) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::ResumeFailed);
                        reap_process(&process, group.as_ref()).await;
                        let stderr = stderr_tail.snapshot_settled().await;
                        return Err(acp_session_error(
                            profile,
                            "ACP session/resume failed",
                            error,
                            stderr,
                        ));
                    }
                }
            } else if handshake.supports_load() {
                new_session = false;
                #[cfg(all(test, holon_lib_test_shard = "a"))]
                observe_session_path(self, SessionPath::LoadRequested);
                match client
                    .load_session(session_load_params(
                        &persisted.resume_session_id,
                        execution,
                        profile,
                    ))
                    .await
                {
                    Ok(session) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::LoadSucceeded);
                        client
                            .drain_session_updates(&persisted.resume_session_id)
                            .await;
                        session
                    }
                    Err(AcpError::SessionNotFound { .. }) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::NewAfterLoadNotFound);
                        rotation = Some(AcpSessionRotation {
                            previous_session_id: persisted.resume_session_id.clone(),
                            reason: "load_session_not_found",
                        });
                        new_session = true;
                        self.rotate_acp_session_state(
                            binding,
                            &persisted.resume_session_id,
                            "load_session_not_found",
                        )
                        .await?;
                        match client
                            .new_session(session_new_params(execution, profile, &handshake))
                            .await
                        {
                            Ok(session) => session,
                            Err(error) => {
                                reap_process(&process, group.as_ref()).await;
                                let stderr = stderr_tail.snapshot_settled().await;
                                return Err(acp_session_error(
                                    profile,
                                    "ACP session/new failed",
                                    error,
                                    stderr,
                                ));
                            }
                        }
                    }
                    Err(error) => {
                        #[cfg(all(test, holon_lib_test_shard = "a"))]
                        observe_session_path(self, SessionPath::LoadFailed);
                        reap_process(&process, group.as_ref()).await;
                        let stderr = stderr_tail.snapshot_settled().await;
                        return Err(acp_session_error(
                            profile,
                            "ACP session/load failed",
                            error,
                            stderr,
                        ));
                    }
                }
            } else {
                #[cfg(all(test, holon_lib_test_shard = "a"))]
                observe_session_path(self, SessionPath::NewNoContinuationCapability);
                rotation = Some(AcpSessionRotation {
                    previous_session_id: persisted.resume_session_id.clone(),
                    reason: "peer_session_unsupported",
                });
                new_session = true;
                self.rotate_acp_session_state(
                    binding,
                    &persisted.resume_session_id,
                    "peer_session_unsupported",
                )
                .await?;
                match client
                    .new_session(session_new_params(execution, profile, &handshake))
                    .await
                {
                    Ok(session) => session,
                    Err(error) => {
                        reap_process(&process, group.as_ref()).await;
                        let stderr = stderr_tail.snapshot_settled().await;
                        return Err(acp_session_error(
                            profile,
                            "ACP session/new failed",
                            error,
                            stderr,
                        ));
                    }
                }
            }
        } else {
            #[cfg(all(test, holon_lib_test_shard = "a"))]
            observe_session_path(
                self,
                if rotation.is_some() {
                    SessionPath::NewBindingMismatch
                } else {
                    SessionPath::NewNoPersistedSession
                },
            );
            match client
                .new_session(session_new_params(execution, profile, &handshake))
                .await
            {
                Ok(session) => session,
                Err(error) => {
                    reap_process(&process, group.as_ref()).await;
                    let stderr = stderr_tail.snapshot_settled().await;
                    return Err(acp_session_error(
                        profile,
                        "ACP session/new failed",
                        error,
                        stderr,
                    ));
                }
            }
        };

        let current_model = session.current_model_id().map(str::to_owned);
        let current_thinking_level = session.current_thinking_level().map(str::to_owned);
        if let Err(error) = self
            .persist_acp_session_state(
                &binding.profile,
                &session.session_id,
                &bound_execution_root,
                &bound_additional_dirs,
                current_model,
                current_thinking_level,
            )
            .await
        {
            reap_process(&process, group.as_ref()).await;
            return Err(error.context("persist ACP session state"));
        }

        // Grants belong to the logical session credential. A resumed session
        // keeps them; a new or rebuilt session starts empty so `allow_always`
        // can never transfer across a rotation.
        let session_grants = if !new_session {
            state
                .acp_session_state
                .as_ref()
                .filter(|persisted| persisted.resume_session_id == session.session_id)
                .map(|persisted| persisted.session_grants.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        gate.load_grants(&session_grants);

        let bound_access = gate.access;
        let bound_writable = gate.writable;
        let bound_process_execution_exposed = gate.process_execution_exposed;
        let bound_interactive = gate.mode.is_interactive();
        let bound_disable_telemetry = profile.disable_telemetry;
        let bound_dangerously_skip_permissions = profile.dangerously_skip_permissions;
        let bound_thinking_level = profile.session_options.thinking_level;
        let bound_mode = profile.session_options.mode.clone();
        let prompt_capabilities = handshake.agent_capabilities.prompt_capabilities.clone();
        let bound_sandbox = profile.sandbox;
        let bound_log_file = profile.log_file.clone();
        let bound_control_env = control_env.clone();
        let bound_cache_key = cache_key;
        Ok(AcpSessionAcquire {
            session: AcpResidentSession {
                client,
                gate,
                process,
                group,
                session_id: session.session_id.clone(),
                profile: binding.profile.clone(),
                bound_execution_root,
                bound_additional_dirs,
                bound_access,
                bound_writable,
                bound_process_execution_exposed,
                bound_interactive,
                bound_disable_telemetry,
                bound_dangerously_skip_permissions,
                bound_thinking_level,
                bound_mode,
                prompt_capabilities,
                bound_sandbox,
                bound_log_file,
                bound_control_env,
                bound_cache_key,
                stderr_tail,
                harness_default_thinking_level: session.current_thinking_level().map(str::to_owned),
                session_thinking_modified: false,
                model_info: session,
                accepted_model: None,
                model_attempt: None,
                thinking_attempt: None,
                last_used: tokio::time::Instant::now(),
            },
            new_session,
            rotation,
            prompt_role: if new_session && !supports_system_prompt(&handshake) {
                profile.role.clone()
            } else {
                None
            },
        })
    }

    async fn store_acp_session(&self, mut session: AcpResidentSession) {
        let session_id = session.session_id.clone();
        let stored_at = tokio::time::Instant::now();
        session.last_used = stored_at;
        *self.inner.acp_session.lock().await = Some(Box::new(session));
        self.schedule_acp_idle_retirement(session_id, stored_at);
    }

    fn publish_live_acp_model(&self, session: &AcpResidentSession) {
        *self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(super::acp_model::LiveAcpModel {
            choices: session
                .model_info
                .model_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpModelChoice {
                    id: choice.id,
                    name: choice.name,
                })
                .collect(),
            current_model: session.model_info.current_model_id().map(str::to_owned),
            attempt: session.model_attempt.clone(),
            has_thinking_advertisement: session.model_info.has_thinking_level_advertisement(),
            thinking_choices: session
                .model_info
                .thinking_level_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpThinkingChoice {
                    value: choice.value,
                    name: choice.name,
                })
                .collect(),
            current_thinking_level: session
                .model_info
                .current_thinking_level()
                .map(str::to_owned),
            thinking_attempt: session.thinking_attempt.clone(),
        });
    }

    fn clear_live_acp_model(&self) {
        *self
            .inner
            .acp_model_live
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    async fn prepare_acp_model(
        &self,
        session: &mut AcpResidentSession,
        model_request: super::acp_model::EffectiveModelRequest,
        thinking_request: super::acp_model::EffectiveThinkingRequest,
        profile: &ResolvedProfile,
    ) -> Result<()> {
        use holon_acp::SessionModelSelection;
        use holon_domain::AcpModelAttempt;
        session
            .client
            .take_session_updates(&session.session_id, |update| {
                if let SessionUpdate::ConfigOptionUpdate { config_options } = update {
                    session.model_info.apply_config_options(config_options);
                    session.accepted_model = None;
                }
            })
            .await;

        // Step 1: Select model FIRST so `session/set_config_option` refreshes
        // `configOptions` with the active model's actual `thought_level` options.
        let previous_model = session.model_info.current_model_id().map(str::to_owned);
        if let Some(model) = model_request.model.as_deref() {
            let (attempt, failure) = if session.accepted_model.as_deref() == Some(model)
                && session.model_info.current_model_id().is_none()
            {
                (AcpModelAttempt::Accepted, None)
            } else {
                session.accepted_model = None;
                match session
                    .client
                    .select_session_model(&mut session.model_info, model)
                    .await
                {
                    Ok(SessionModelSelection::Accepted) => {
                        session.accepted_model = Some(model.to_owned());
                        (AcpModelAttempt::Accepted, None)
                    }
                    Ok(SessionModelSelection::Confirmed) => (AcpModelAttempt::Confirmed, None),
                    Err(error) => (
                        AcpModelAttempt::Failed,
                        Some(acp_session_error(
                            profile,
                            "ACP model selection failed",
                            error,
                            session.stderr_tail.snapshot(),
                        )),
                    ),
                }
            };
            let failure = match failure {
                Some(error) => Some(
                    self.acp_model_failure_with_cached_choices(session, error)
                        .await,
                ),
                None => None,
            };
            session.model_attempt = Some((
                model_request,
                attempt,
                failure.as_ref().map(|e| format!("{e:#}")),
            ));
            if let Some(error) = failure {
                self.record_live_acp_model(session).await?;
                return Err(error);
            }
            if session.model_info.current_model_id().map(str::to_owned) != previous_model {
                session.harness_default_thinking_level = session
                    .model_info
                    .current_thinking_level()
                    .map(str::to_owned);
                session.session_thinking_modified = false;
            }
        } else {
            session.model_attempt = None;
        }

        // Step 2: Apply thinking level SECOND against the refreshed `configOptions`.
        let thinking_failure = if let Some(requested_thinking) =
            thinking_request.thinking_level.as_deref()
        {
            if session.model_info.has_thinking_level_advertisement() {
                let before_thinking = session
                    .model_info
                    .current_thinking_level()
                    .map(str::to_owned);
                let (attempt, failure) = match session
                    .client
                    .select_session_thinking_level(&mut session.model_info, requested_thinking)
                    .await
                {
                    Ok(SessionModelSelection::Confirmed) => {
                        let after_thinking = session
                            .model_info
                            .current_thinking_level()
                            .map(str::to_owned);
                        if after_thinking != before_thinking
                            || after_thinking != session.harness_default_thinking_level
                        {
                            session.session_thinking_modified = true;
                        }
                        (AcpModelAttempt::Confirmed, None)
                    }
                    Ok(SessionModelSelection::Accepted) => {
                        session.session_thinking_modified = true;
                        (AcpModelAttempt::Accepted, None)
                    }
                    Err(error) => (
                        AcpModelAttempt::Failed,
                        Some(acp_session_error(
                            profile,
                            "ACP thinking level selection failed",
                            error,
                            session.stderr_tail.snapshot(),
                        )),
                    ),
                };
                session.thinking_attempt = Some((
                    thinking_request,
                    attempt,
                    failure.as_ref().map(|e| format!("{e:#}")),
                ));
                failure
            } else if holon_acp::ThinkingLevel::parse_wire_or_config(requested_thinking).is_some() {
                // Legacy harness without `configOptions`: thinking level was
                // sent via `session/new` / `session/resume` `_meta.thinkingLevel`.
                session.thinking_attempt =
                    Some((thinking_request, AcpModelAttempt::Accepted, None));
                None
            } else {
                let error = anyhow!(
                        "unknown ACP thinking_level `{requested_thinking}` for legacy harness `{}`; supported values: `low`, `medium`, `high`, `extra`, `max`",
                        profile.spec.name
                    );
                session.thinking_attempt = Some((
                    thinking_request,
                    AcpModelAttempt::Failed,
                    Some(format!("{error:#}")),
                ));
                Some(error)
            }
        } else {
            session.thinking_attempt = None;
            if session.model_info.has_thinking_level_advertisement()
                && session.session_thinking_modified
            {
                if let Some(default_level) = session.harness_default_thinking_level.clone() {
                    match session
                        .client
                        .select_session_thinking_level(&mut session.model_info, &default_level)
                        .await
                    {
                        Ok(_) => {
                            session.session_thinking_modified = false;
                            None
                        }
                        Err(error) => Some(acp_session_error(
                            profile,
                            "ACP thinking level reset failed",
                            error,
                            session.stderr_tail.snapshot(),
                        )),
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        self.record_live_acp_model(session).await?;
        match thinking_failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// A harness that advertises no models leaves the selection error without
    /// candidates; fall back to the choices cached for this profile.
    async fn acp_model_failure_with_cached_choices(
        &self,
        session: &AcpResidentSession,
        error: anyhow::Error,
    ) -> anyhow::Error {
        if !session.model_info.model_choices().is_empty() {
            return error;
        }
        let Some(cache_key) = session.bound_cache_key.clone() else {
            return error;
        };
        let cached = self.acp_model_cache().get(&cache_key);
        match cached {
            Some(cached) if !cached.models.is_empty() => {
                let choices = cached
                    .models
                    .iter()
                    .map(|choice| format!("`{}`", choice.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                let error_text = format!("{error:#}");
                let message = format!(
                    "{error_text}; harness advertised no models in this session; models previously advertised for this profile: {choices}"
                );
                error.context(message)
            }
            _ => error,
        }
    }

    async fn record_live_acp_model(&self, session: &AcpResidentSession) -> Result<()> {
        self.publish_live_acp_model(session);
        let current_model = session.model_info.current_model_id().map(str::to_owned);
        let current_thinking_level = session
            .model_info
            .current_thinking_level()
            .map(str::to_owned);
        let has_model_adv = session.model_info.has_model_advertisement();
        let has_thinking_adv = session.model_info.has_thinking_level_advertisement();
        if let Some(cache_key) = session.bound_cache_key.clone() {
            let models: Vec<holon_domain::AcpModelChoice> = session
                .model_info
                .model_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpModelChoice {
                    id: choice.id,
                    name: choice.name,
                })
                .collect();
            let thinking_choices: Vec<holon_domain::AcpThinkingChoice> = session
                .model_info
                .thinking_level_choices()
                .into_iter()
                .map(|choice| holon_domain::AcpThinkingChoice {
                    value: choice.value,
                    name: choice.name,
                })
                .collect();
            if !models.is_empty()
                || has_model_adv
                || !thinking_choices.is_empty()
                || has_thinking_adv
            {
                if let Err(error) = self.acp_model_cache().save_live(
                    cache_key,
                    models,
                    has_model_adv,
                    current_model.clone(),
                    thinking_choices,
                    session.harness_default_thinking_level.clone(),
                    has_thinking_adv,
                ) {
                    tracing::warn!(
                        profile = %session.profile,
                        %error,
                        "failed to persist ACP profile model choices cache"
                    );
                }
            }
        }
        if current_model.is_some() || has_thinking_adv {
            let session_id = &session.session_id;
            self.update_agent_state(|state| {
                if let Some(current) = state
                    .acp_session_state
                    .as_mut()
                    .filter(|s| &s.resume_session_id == session_id)
                {
                    if let Some(model) = current_model {
                        current.current_model = Some(model);
                    }
                    if has_thinking_adv {
                        current.current_thinking_level = current_thinking_level;
                    }
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    fn acp_idle_retirement(&self) -> Duration {
        self.inner.config_snapshot.load().acp.idle_retirement()
    }

    fn schedule_acp_idle_retirement(
        &self,
        session_id: String,
        expected_last_used: tokio::time::Instant,
    ) {
        let runtime = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                let sleep_for = {
                    let Some(inner) = runtime.upgrade() else {
                        return;
                    };
                    let runtime = super::RuntimeHandle { inner };
                    match runtime
                        .step_acp_idle_retirement(&session_id, expected_last_used)
                        .await
                    {
                        AcpIdleRetirementStep::Stop => return,
                        AcpIdleRetirementStep::Retire(resident) => {
                            reap_process(&resident.process, resident.group.as_ref()).await;
                            return;
                        }
                        AcpIdleRetirementStep::Sleep(remaining) => remaining,
                    }
                };
                tokio::time::sleep(sleep_for).await;
            }
        });
    }

    async fn step_acp_idle_retirement(
        &self,
        expected_session_id: &str,
        expected_last_used: tokio::time::Instant,
    ) -> AcpIdleRetirementStep {
        let idle_retirement = self.acp_idle_retirement();
        let mut slot = self.inner.acp_session.lock().await;
        let Some(session) = slot.as_ref() else {
            return AcpIdleRetirementStep::Stop;
        };
        if session.session_id != expected_session_id || session.last_used != expected_last_used {
            return AcpIdleRetirementStep::Stop;
        }
        let remaining = idle_retirement.saturating_sub(session.last_used.elapsed());
        if remaining.is_zero() {
            self.clear_live_acp_model();
            match slot.take() {
                Some(resident) => AcpIdleRetirementStep::Retire(resident),
                None => AcpIdleRetirementStep::Stop,
            }
        } else {
            AcpIdleRetirementStep::Sleep(remaining)
        }
    }

    pub(crate) async fn retire_acp_session(&self, _reason: &str) {
        let resident = {
            let mut slot = self.inner.acp_session.lock().await;
            self.clear_live_acp_model();
            slot.take()
        };
        if let Some(resident) = resident {
            reap_process(&resident.process, resident.group.as_ref()).await;
        }
    }

    fn recent_brief_recovery_summary(
        &self,
        agent_id: &str,
        current_turn_id: &str,
    ) -> Option<String> {
        match self.runtime_db().evidence().recent_briefs(agent_id, 5) {
            Ok(briefs) => briefs.into_iter().rev().find_map(|brief| {
                if brief.turn_id.as_deref() == Some(current_turn_id) {
                    return None;
                }
                bounded_recovery_summary_text(&brief.text)
            }),
            Err(error) => {
                tracing::warn!(
                    agent_id = %agent_id,
                    error = %error,
                    "failed to load recent brief summary for rotated ACP session handoff"
                );
                None
            }
        }
    }

    /// Run one delegated turn inside an external ACP harness.
    ///
    /// The turn is bounded: the harness answers with a single terminal message
    /// per `session/prompt`, and the driver settles the turn with that text.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_acp_turn(
        &self,
        agent_id: &str,
        prompt: &str,
        attachments: &[super::agent_message_delivery::MaterializedPromptAttachment],
        execution: &EffectiveExecution,
        binding: &AcpDriverBinding,
        turn: &AcpTurnMetadata,
        cancel: CancellationToken,
    ) -> Result<AcpTurnResult> {
        let config = self.inner.config_snapshot.load().acp.clone();
        let acp_config = &config;
        let mut profile = resolve_profile(acp_config, binding, execution)?;
        let raw_request = self
            .runtime_db()
            .acp_model_request(agent_id, self.instance_incarnation())
            .await?;
        let profile_thinking = acp_config
            .profile(&binding.profile)
            .and_then(|profile| profile.thinking_level.clone());
        let request = raw_request.resolve_model(profile.session_options.model.take());
        let thinking_request =
            raw_request.resolve_thinking(profile_thinking, request.model.clone());
        profile.session_options.model.clone_from(&request.model);
        profile.session_options.thinking_level = thinking_request
            .thinking_level
            .as_deref()
            .and_then(holon_acp::ThinkingLevel::parse_wire_or_config);
        self.record_acp_launch_decision(agent_id, binding, &profile, turn)
            .await?;
        let interaction: Option<Arc<dyn AcpInteractionChannel>> =
            profile.permission_mode.is_interactive().then(|| {
                Arc::new(AcpInteractionBroker::new(
                    Arc::downgrade(&self.inner),
                    agent_id,
                    profile.interaction_timeout,
                )) as Arc<dyn AcpInteractionChannel>
            });
        let effective_access = effective_acp_workspace_access(execution, profile.sandbox);
        let gate = Arc::new(AcpPermissionGate::with_effective_access(
            execution,
            effective_access,
            profile.permission_mode,
            interaction,
        ));
        let previous_state = self.agent_state().await?;
        let cache_key = super::acp_model::resolve_acp_model_cache_key(
            &crate::types::AgentExecutionDriver {
                kind: crate::types::AgentExecutionDriverKind::Acp,
                harness_profile: Some(binding.profile.clone()),
                role: binding.role.clone(),
            },
            acp_config,
            Some(execution.workspace.execution_root()),
            execution.workspace.access_mode(),
        );
        let control_env =
            Box::pin(self.resolve_acp_control_env(agent_id, turn.authority_class)).await?;
        let acquired = Box::pin(self.acquire_acp_session(
            &profile,
            binding,
            execution,
            gate,
            &control_env,
            cache_key,
            thinking_request.thinking_level.is_some(),
        ))
        .await?;
        let AcpSessionAcquire {
            mut session,
            rotation,
            prompt_role,
            ..
        } = acquired;
        if let Err(error) = self
            .prepare_acp_model(&mut session, request, thinking_request, &profile)
            .await
        {
            self.store_acp_session(session).await;
            return Err(error);
        }
        let session_id = session.session_id.clone();
        let control = AcpSessionControl {
            cancel: session.client.cancel_handle(session_id.clone()),
            process: Arc::clone(&session.process),
            group: session.group.clone(),
        };

        let recovery_summary = if rotation.is_some() {
            turn.prior_recovery_summary
                .as_deref()
                .and_then(bounded_recovery_summary_text)
                .or_else(|| bounded_recovery_summary(&previous_state))
                .or_else(|| self.recent_brief_recovery_summary(agent_id, &turn.turn_id))
        } else {
            None
        };
        let handoff = recovery_handoff_prompt(
            prompt,
            prompt_role.as_deref(),
            rotation.as_ref(),
            recovery_summary.as_deref(),
        );
        #[cfg(all(test, holon_lib_test_shard = "a"))]
        real_agy_smoke::observe_prompt(self, &handoff);
        let mut updates = Vec::new();
        let mut live = AcpLiveProgress::new(agent_id, &session_id, turn);
        let outcome = async {
            // The ACP callback is synchronous. Only poll the prompt while
            // waiting for an update or result, not while writing activity.
            let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
            let outcome = {
                let prompt_blocks = build_acp_prompt_blocks(
                    &self.agent_home(),
                    handoff,
                    attachments,
                    &session.prompt_capabilities,
                    ACP_INLINE_IMAGE_MAX_BYTES,
                    ACP_INLINE_IMAGE_TOTAL_MAX_BYTES,
                );
                let prompt_future = session.client.prompt(
                    PromptParams {
                        session_id: session_id.clone(),
                        prompt: prompt_blocks,
                    },
                    move |update| {
                        let _ = send.send(update.clone());
                    },
                );
                tokio::pin!(prompt_future);
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break Outcome::Cancelled,
                        Some(update) = receive.recv() => {
                            if live.record(self, turn, &update).await? {
                                // The conversation cursor advances on audit events,
                                // not just on activity source revisions. Emit a
                                // metadata-only event after the source commits.
                                self.append_audit_event(
                                    "acp_activity_updated",
                                    json!({"agent_id": agent_id, "turn_id": turn.turn_id}),
                                ).await?;
                            }
                            updates.push(update);
                        }
                        result = &mut prompt_future => break Outcome::Settled(result),
                    }
                }
            };
            // The final protocol response can drain callbacks in the same
            // poll. Consume only the updates the live loop hasn't handled.
            while let Ok(update) = receive.try_recv() {
                live.record(self, turn, &update).await?;
                updates.push(update);
            }
            Ok::<_, anyhow::Error>(outcome)
        }
        .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                self.clear_live_acp_model();
                control.cancel_and_reap().await;
                return Err(error.context("persisting ACP conversation progress"));
            }
        };

        let projection = project_updates(&updates);
        let stop_reason = match &outcome {
            Outcome::Settled(Ok(result)) => stop_reason_label(&result.stop_reason).to_string(),
            Outcome::Settled(Err(_)) => "acp_error".to_string(),
            Outcome::Cancelled => "cancelled".to_string(),
        };
        if !matches!(&outcome, Outcome::Settled(Ok(_))) {
            control.cancel_and_reap().await;
        }
        if let Err(error) = self
            .persist_acp_session_grants(session_id.as_str(), session.gate.grants())
            .await
        {
            self.clear_live_acp_model();
            if matches!(&outcome, Outcome::Settled(Ok(_))) {
                control.cancel_and_reap().await;
            }
            return Err(error);
        }
        if let Err(error) = self
            .record_acp_projection_events(agent_id, session_id.as_str(), &projection)
            .await
        {
            self.clear_live_acp_model();
            if matches!(&outcome, Outcome::Settled(Ok(_))) {
                control.cancel_and_reap().await;
            }
            return Err(error);
        }
        // Replace the live assistant activity with the settled round without
        // introducing a second assistant activity or replaying tool states.
        let mut entry = acp_assistant_round_entry(
            agent_id,
            &projection,
            &stop_reason,
            session.gate.drain(),
            session_id.as_str(),
            turn,
        );
        entry.id = live.assistant.id;
        entry.created_at = live.assistant.created_at;
        if let Err(error) = self.persist_transcript_evidence(&entry).await {
            self.clear_live_acp_model();
            if matches!(&outcome, Outcome::Settled(Ok(_))) {
                control.cancel_and_reap().await;
            }
            return Err(error);
        }
        let transcript_entry_id = entry.id;

        match outcome {
            Outcome::Settled(Ok(_)) => {
                if let Some(config_options) =
                    updates.into_iter().rev().find_map(|update| match update {
                        SessionUpdate::ConfigOptionUpdate { config_options } => {
                            Some(config_options)
                        }
                        _ => None,
                    })
                {
                    session.model_info.apply_config_options(config_options);
                    session.accepted_model = None;
                    if let Err(error) = self.record_live_acp_model(&session).await {
                        self.clear_live_acp_model();
                        control.cancel_and_reap().await;
                        return Err(error);
                    }
                }
                session.last_used = tokio::time::Instant::now();
                self.store_acp_session(session).await;
            }
            Outcome::Settled(Err(error)) => {
                self.clear_live_acp_model();
                let stderr = session.stderr_tail.snapshot_settled().await;
                return Err(acp_client_error_with_stderr(
                    &profile.spec.name,
                    "ACP session/prompt failed",
                    error,
                    stderr,
                ));
            }
            Outcome::Cancelled => {
                self.clear_live_acp_model();
                return Err(anyhow!("ACP turn cancelled before the harness settled"));
            }
        }

        if projection.text.trim().is_empty() {
            return Ok(AcpTurnResult {
                text: "ACP harness completed without textual output".into(),
                transcript_entry_id,
            });
        }
        Ok(AcpTurnResult {
            text: projection.text,
            transcript_entry_id,
        })
    }

    /// Append one event per observable ACP update family.
    ///
    /// Plan, subagent, and usage updates are evidence only. They never create
    /// model blocks, tool dispatch, or Holon supervision. The audited payload
    /// keeps the `acp_v1` marker so consumers can apply the wire contract.
    async fn record_acp_projection_events(
        &self,
        agent_id: &str,
        session_id: &str,
        projection: &AcpTurnProjection,
    ) -> Result<()> {
        for evidence in &projection.evidence {
            match evidence.get("kind").and_then(Value::as_str) {
                Some("plan") => {
                    self.append_audit_event(
                        "acp_plan_updated",
                        json!({
                            "driver": "acp",
                            "format": ACP_PROVIDER_DATA_FORMAT,
                            "agent_id": agent_id,
                            "session_id": session_id,
                            "plan": evidence.get("entries").cloned().unwrap_or(Value::Null),
                        }),
                    )
                    .await?;
                }
                Some("subagents") => {
                    self.append_audit_event(
                        "acp_subagents_updated",
                        json!({
                            "driver": "acp",
                            "format": ACP_PROVIDER_DATA_FORMAT,
                            "agent_id": agent_id,
                            "session_id": session_id,
                            "subagent": evidence.get("update").cloned().unwrap_or(Value::Null),
                        }),
                    )
                    .await?;
                }
                _ => {}
            }
        }
        if let Some(usage) = &projection.usage {
            self.append_audit_event(
                "acp_usage_updated",
                json!({
                    "driver": "acp",
                    "format": ACP_PROVIDER_DATA_FORMAT,
                    "agent_id": agent_id,
                    "session_id": session_id,
                    "usage": usage,
                }),
            )
            .await?;
        }
        Ok(())
    }

    /// Binding for an agent whose inner loop is owned by an ACP harness.
    pub(crate) async fn acp_driver_binding(&self) -> Result<Option<AcpDriverBinding>> {
        let state = self.agent_state().await?;
        if state.execution_driver.is_native() {
            return Ok(None);
        }
        let config = self.inner.config_snapshot.load().acp.clone();
        let profile = state
            .execution_driver
            .harness_profile
            .clone()
            .or(config.default_harness_profile)
            .unwrap_or_else(|| holon_acp::antigravity::NAME.to_string());
        Ok(Some(AcpDriverBinding {
            profile,
            role: state.execution_driver.role,
        }))
    }

    /// Persist an explicit execution-driver selection on this agent.
    pub(crate) async fn apply_execution_driver(
        &self,
        driver: crate::types::AgentExecutionDriver,
    ) -> Result<()> {
        self.update_agent_state(|state| {
            state.execution_driver = driver;
            Ok(())
        })
        .await?;
        Ok(())
    }
}

/// How one ACP turn ended.
enum Outcome {
    Settled(Result<holon_acp::PromptResult, holon_acp::AcpError>),
    Cancelled,
}

pub(crate) struct AcpTurnResult {
    pub(crate) text: String,
    pub(crate) transcript_entry_id: String,
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
#[path = "acp_real_agy_smoke.rs"]
pub(super) mod real_agy_smoke;

#[cfg(all(test, holon_lib_test_shard = "a"))]
use real_agy_smoke::{observe_session_path, SessionPath};

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod acp_driver_tests {
    use super::*;
    use holon_acp::protocol::{ContentBlock, PlanEntry, UsageCost};
    use holon_acp::PermissionOption;

    fn execution(root: &std::path::Path, writable: bool) -> EffectiveExecution {
        let access = if writable {
            crate::system::WorkspaceAccessMode::ExclusiveWrite
        } else {
            crate::system::WorkspaceAccessMode::SharedRead
        };
        let view = crate::system::WorkspaceView::new(
            Some("ws-acp".into()),
            root.to_path_buf(),
            root.to_path_buf(),
            root.to_path_buf(),
            None,
            Some(access),
            crate::system::WorkspaceProjectionKind::CanonicalRoot,
            None,
        )
        .expect("workspace view");
        EffectiveExecution {
            profile: crate::system::ExecutionProfile::default(),
            workspace: view,
            scope: crate::system::ExecutionScopeKind::AgentTurn,
            attached_workspaces: Vec::new(),
        }
    }

    fn unattended_gate(execution: &EffectiveExecution) -> AcpPermissionGate {
        AcpPermissionGate::new(execution, AcpPermissionMode::Unattended, None)
    }

    #[test]
    fn projects_thought_tool_and_read_only_session_updates() {
        // case=mixed_blocks_and_evidence
        let projection = project_updates(&[
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("planning"),
            },
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("done"),
            },
            SessionUpdate::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: "call-1".into(),
                    kind: Some("read".into()),
                    raw_input: Some(json!({"path": "src/lib.rs"})),
                    ..ToolCall::default()
                },
            },
            SessionUpdate::UsageUpdate {
                used: 12,
                size: 100,
                cost: Some(UsageCost {
                    amount: 0.01,
                    currency: "USD".into(),
                }),
            },
            SessionUpdate::Plan {
                entries: vec![PlanEntry::default()],
            },
        ]);
        assert_eq!(projection.text, "done", "case=mixed_blocks_and_evidence");
        assert!(
            matches!(projection.blocks[0], ModelBlock::ReasoningText { .. }),
            "case=mixed_blocks_and_evidence"
        );
        assert!(
            matches!(projection.blocks[1], ModelBlock::Text { .. }),
            "case=mixed_blocks_and_evidence"
        );
        assert!(
            matches!(projection.blocks[2], ModelBlock::ProviderToolUse { .. }),
            "case=mixed_blocks_and_evidence"
        );
        let usage = projection.usage.expect("case=mixed_blocks_and_evidence");
        assert_eq!(
            usage["scope"], "acp_session_context_window",
            "case=mixed_blocks_and_evidence"
        );
        assert_eq!(usage["used"], 12, "case=mixed_blocks_and_evidence");
        assert!(
            projection
                .evidence
                .iter()
                .any(|item| item["kind"] == "plan"),
            "case=mixed_blocks_and_evidence"
        );

        // case=read_only_updates_produce_no_model_blocks
        let read_only = project_updates(&[
            SessionUpdate::Plan {
                entries: vec![PlanEntry {
                    content: "step one".into(),
                    priority: None,
                    status: Some("pending".into()),
                }],
            },
            SessionUpdate::SubagentUpdate {
                session_id: "sub-1".into(),
                title: Some("child".into()),
                description: None,
                state: Some(json!("running")),
            },
            SessionUpdate::UsageUpdate {
                used: 10,
                size: 100,
                cost: None,
            },
        ]);
        assert!(
            read_only.blocks.is_empty(),
            "case=read_only_updates_produce_no_model_blocks: plan/subagent/usage updates never create model blocks"
        );
        let plan = read_only
            .evidence
            .iter()
            .find(|entry| entry["kind"] == "plan")
            .expect("case=read_only_updates_produce_no_model_blocks: plan evidence");
        assert_eq!(
            plan["entries"][0]["content"], "step one",
            "case=read_only_updates_produce_no_model_blocks"
        );
        let subagent = read_only
            .evidence
            .iter()
            .find(|entry| entry["kind"] == "subagents")
            .expect("case=read_only_updates_produce_no_model_blocks: subagent evidence");
        assert_eq!(
            subagent["session_update"], "subagent_update",
            "case=read_only_updates_produce_no_model_blocks"
        );
        assert_eq!(
            subagent["update"]["sessionId"], "sub-1",
            "case=read_only_updates_produce_no_model_blocks"
        );
        let usage = read_only
            .usage
            .as_ref()
            .expect("case=read_only_updates_produce_no_model_blocks: usage projection");
        assert_eq!(
            usage["used"], 10,
            "case=read_only_updates_produce_no_model_blocks"
        );
        assert_eq!(
            usage["size"], 100,
            "case=read_only_updates_produce_no_model_blocks"
        );
    }

    #[tokio::test]
    async fn permission_gate_rejects_paths_outside_the_bound_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = unattended_gate(&execution(dir.path(), true));
        let outside = gate
            .decide(&PermissionRequest {
                session_id: "s".into(),
                tool_call: json!({
                    "toolCallId": "call-1",
                    "kind": "read",
                    "rawInput": {"path": "/etc/passwd"}
                }),
                options: vec![
                    PermissionOption {
                        option_id: "allow_once".into(),
                        name: "Allow once".into(),
                        kind: None,
                    },
                    PermissionOption {
                        option_id: "reject_once".into(),
                        name: "Reject".into(),
                        kind: None,
                    },
                ],
            })
            .await;
        assert!(
            matches!(outside, PermissionOutcome::Selected { option_id } if option_id == "reject_once")
        );
        assert_eq!(
            gate.recorded()[0]["reason"],
            "path_outside_bound_execution_root"
        );

        let traversal = format!("{}/../etc/passwd", dir.path().display());
        let rejected_traversal = gate
            .decide(&PermissionRequest {
                session_id: "s".into(),
                tool_call: json!({
                    "toolCallId": "call-traversal",
                    "kind": "read",
                    "rawInput": {"path": traversal}
                }),
                options: vec![PermissionOption {
                    option_id: "reject_once".into(),
                    name: "Reject".into(),
                    kind: None,
                }],
            })
            .await;
        assert!(
            matches!(rejected_traversal, PermissionOutcome::Selected { option_id } if option_id == "reject_once")
        );
        assert_eq!(
            gate.recorded()[1]["reason"],
            "path_outside_bound_execution_root"
        );

        let inside = dir.path().join("src/lib.rs");
        let allowed = gate
            .decide(&PermissionRequest {
                session_id: "s".into(),
                tool_call: json!({
                    "toolCallId": "call-2",
                    "kind": "read",
                    "rawInput": {"path": inside}
                }),
                options: vec![PermissionOption {
                    option_id: "allow_once".into(),
                    name: "Allow once".into(),
                    kind: None,
                }],
            })
            .await;
        assert!(
            matches!(allowed, PermissionOutcome::Selected { option_id } if option_id == "allow_once")
        );
    }

    #[tokio::test]
    async fn read_only_scope_rejects_write_kinds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = unattended_gate(&execution(dir.path(), false));
        let outcome = gate
            .decide(&PermissionRequest {
                session_id: "s".into(),
                tool_call: json!({"toolCallId": "call-3", "kind": "edit"}),
                options: vec![PermissionOption {
                    option_id: "reject_once".into(),
                    name: "Reject".into(),
                    kind: None,
                }],
            })
            .await;
        assert!(matches!(
            outcome,
            PermissionOutcome::Selected { .. } | PermissionOutcome::Cancelled
        ));
        assert_eq!(gate.recorded()[0]["reason"], "bound_workspace_is_read_only");
    }

    #[test]
    fn permission_gate_does_not_treat_persistent_allow_as_allow_once() {
        let request = PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({"toolCallId": "call-4", "kind": "read"}),
            options: vec![
                PermissionOption {
                    option_id: "allow_session".into(),
                    name: "Allow for session".into(),
                    kind: None,
                },
                PermissionOption {
                    option_id: "reject_once".into(),
                    name: "Reject".into(),
                    kind: None,
                },
            ],
        };
        assert_eq!(allow_once_option(&request), None);
    }

    #[test]
    fn resume_binding_matches_exact_profile_root_and_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = execution(dir.path(), true);
        let (root, exec_dirs) = execution_binding(&exec);
        assert_eq!(root, dir.path().to_string_lossy(), "case=execution_binding");
        assert!(
            binding_matches(
                "antigravity",
                &root,
                &exec_dirs,
                "antigravity",
                &root,
                &exec_dirs
            ),
            "case=execution_binding"
        );

        let dirs = vec!["/srv/shared".to_string()];
        for (case, other_profile, other_root, other_dirs, expected) in [
            ("exact_match", "agy", "/root", dirs.as_slice(), true),
            (
                "different_profile",
                "other",
                "/root",
                dirs.as_slice(),
                false,
            ),
            ("different_root", "agy", "/root2", dirs.as_slice(), false),
            ("different_dirs", "agy", "/root", &[][..], false),
        ] {
            assert_eq!(
                binding_matches("agy", "/root", &dirs, other_profile, other_root, other_dirs),
                expected,
                "case={case}"
            );
        }
    }

    #[test]
    fn recovery_handoff_only_injects_a_summary_when_one_is_available() {
        assert_eq!(
            recovery_handoff_prompt("next step", Some("planner"), None, None),
            handoff_prompt("next step", Some("planner"))
        );
        assert_eq!(
            recovery_handoff_prompt("next step", None, None, Some("")),
            handoff_prompt("next step", None)
        );
        let with_summary = recovery_handoff_prompt("next step", None, None, Some("last words"));
        assert!(with_summary
            .starts_with("Bounded handoff from the previous ACP session:\nlast words\n\n"));
        assert!(with_summary.ends_with(&handoff_prompt("next step", None)));

        let rotation = AcpSessionRotation {
            previous_session_id: "sess-old".into(),
            reason: "binding_mismatch",
        };
        let rotated_without_summary =
            recovery_handoff_prompt("next step", None, Some(&rotation), None);
        assert!(rotated_without_summary.contains("sess-old"));
        assert!(rotated_without_summary.contains("binding_mismatch"));
        assert!(rotated_without_summary.contains("holon transcript --limit 20"));
        assert!(rotated_without_summary.ends_with(&handoff_prompt("next step", None)));
    }

    #[test]
    fn acp_session_state_decodes_legacy_payload_without_optional_fields() {
        // Older state payloads predate the additional-directory and model fields.
        let legacy = serde_json::json!({
            "acp_profile": "antigravity",
            "resume_session_id": "sess-1",
            "bound_execution_root": "/root",
        });
        let decoded_legacy: crate::types::AcpSessionState =
            serde_json::from_value(legacy).expect("decode legacy");
        assert!(decoded_legacy.bound_additional_dirs.is_empty());
        assert_eq!(decoded_legacy.current_model, None);
    }

    // --- Continuity: hot reuse, idle retirement, and degraded rotation. ---

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use holon_acp::jsonrpc::Frame;
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    mod access_matrix_tests;
    mod authenticate_tests;
    mod continuity_tests;
    mod model_tests;

    use crate::context::ContextConfig;
    use crate::provider::StubProvider;
    use crate::runtime::RuntimeHandle;
    use crate::system::process::ProcessOutput;
    use crate::system::RunningProcessExitStatus;

    /// How the mock peer answers session continuation calls.
    #[derive(Clone, Default)]
    struct TestPeerConfig {
        supports_resume: bool,
        supports_load: bool,
        resume_missing: bool,
        /// Error response for `session/prompt`, used to exercise ACP failure paths.
        prompt_error: Option<holon_acp::RpcError>,
        model_behavior: TestPeerModelBehavior,
    }

    #[derive(Clone, Copy, Default)]
    enum TestPeerModelBehavior {
        #[default]
        Unsupported,
        AcceptMeta,
        Legacy,
        ModelTimeout,
        Modern,
        ModernWithThinking,
    }

    impl TestPeerModelBehavior {
        fn modern_with_thinking_options(model: &str, thinking: Option<&str>) -> Value {
            let model_opt = json!({
                "category": "model",
                "type": "select",
                "id": "model",
                "currentValue": model,
                "options": [
                    {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                    {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                    {"value": "gemini-pro-orchestrator", "name": "Orchestrator"}
                ]
            });
            match model {
                "gemini-pro-orchestrator" => json!([model_opt]),
                "claude-opus-5-5" => json!([
                    model_opt,
                    {
                        "category": "thought_level",
                        "type": "select",
                        "id": "thought_level",
                        "name": "Thinking Level",
                        "currentValue": thinking.unwrap_or("high"),
                        "options": [
                            {"value": "low", "name": "Low"},
                            {"value": "medium", "name": "Medium"},
                            {"value": "high", "name": "High"}
                        ]
                    }
                ]),
                _ => json!([
                    model_opt,
                    {
                        "category": "thought_level",
                        "type": "select",
                        "id": "thought_level",
                        "name": "Thinking Level",
                        "currentValue": thinking.unwrap_or("high"),
                        "options": [
                            {"value": "low", "name": "Low"},
                            {"value": "medium", "name": "Medium"},
                            {"value": "high", "name": "High"},
                            {"value": "xhigh", "name": "Extra"}
                        ]
                    }
                ]),
            }
        }

        fn session_info(self, session_id: &str, params: &Option<Value>) -> Value {
            let mut response = json!({ "sessionId": session_id });
            match self {
                Self::Unsupported => {}
                Self::AcceptMeta | Self::Legacy | Self::ModelTimeout => {
                    let model = if matches!(self, Self::AcceptMeta) {
                        params
                            .as_ref()
                            .and_then(|params| params.pointer("/_meta/model"))
                            .and_then(Value::as_str)
                            .unwrap_or("harness-default")
                    } else {
                        "harness-default"
                    };
                    response["models"] = json!({"currentModelId": model});
                }
                Self::Modern => {
                    response["configOptions"] = json!([{
                        "category": "model", "type": "select", "id": "test-model-option",
                        "currentValue": "harness-default",
                        "options": [
                            {"value": "harness-default", "name": "Harness default"},
                            {"value": "selected-model", "name": "Selected model"}
                        ]
                    }]);
                }
                Self::ModernWithThinking => {
                    response["configOptions"] =
                        Self::modern_with_thinking_options("gemini-4-neon", Some("high"));
                }
            }
            response
        }
    }

    /// Session ids are unique per mock connection so a rotated session is
    /// distinguishable from the retired one, matching real peers.
    static TEST_PEER_SESSION_SEQ: AtomicUsize = AtomicUsize::new(0);

    #[derive(Default)]
    struct TestPeerLogState {
        handshakes: usize,
        methods: Vec<String>,
        prompts: Vec<(String, String)>,
        prompt_blocks: Vec<Vec<Value>>,
        new_sessions: Vec<String>,
        new_session_system_prompts: Vec<Option<String>>,
        resumed_sessions: Vec<String>,
        session_meta: Vec<(String, Value)>,
        config_option_calls: Vec<(String, String)>,
        spawn_envs: Vec<std::collections::BTreeMap<String, String>>,
    }

    /// What the mock peer observed across every connection it served.
    #[derive(Default)]
    struct TestPeerLog {
        state: std::sync::Mutex<TestPeerLogState>,
        model_attempt_started: tokio::sync::Notify,
        release_model_attempt: tokio::sync::Notify,
    }

    impl TestPeerLog {
        fn handshakes(&self) -> usize {
            self.state.lock().unwrap().handshakes
        }

        fn method_count(&self, method: &str) -> usize {
            self.state
                .lock()
                .unwrap()
                .methods
                .iter()
                .filter(|seen| *seen == method)
                .count()
        }

        fn prompts(&self) -> Vec<(String, String)> {
            self.state.lock().unwrap().prompts.clone()
        }

        fn prompt_blocks(&self) -> Vec<Vec<Value>> {
            self.state.lock().unwrap().prompt_blocks.clone()
        }

        fn new_sessions(&self) -> Vec<String> {
            self.state.lock().unwrap().new_sessions.clone()
        }

        fn resumed_sessions(&self) -> Vec<String> {
            self.state.lock().unwrap().resumed_sessions.clone()
        }

        fn spawn_envs(&self) -> Vec<std::collections::BTreeMap<String, String>> {
            self.state.lock().unwrap().spawn_envs.clone()
        }

        fn session_meta(&self) -> Vec<(String, Value)> {
            self.state.lock().unwrap().session_meta.clone()
        }

        fn config_option_calls(&self) -> Vec<(String, String)> {
            self.state.lock().unwrap().config_option_calls.clone()
        }

        fn new_session_system_prompts(&self) -> Vec<Option<String>> {
            self.state
                .lock()
                .unwrap()
                .new_session_system_prompts
                .clone()
        }
    }

    /// The process-group proof a test harness hands to the reaper.
    #[derive(Default)]
    struct TestProcessGroup {
        empty: AtomicBool,
        graceful_stops: AtomicUsize,
    }

    impl RegisteredProcessGroupProbe for TestProcessGroup {
        fn observe(&self) -> RegisteredProcessGroupQuiescence {
            if self.empty.load(Ordering::SeqCst) {
                RegisteredProcessGroupQuiescence::Empty
            } else {
                RegisteredProcessGroupQuiescence::NonEmpty
            }
        }
    }

    /// Stand-in for the spawned `agy acp` process.
    struct TestHarnessProcess {
        group: Arc<TestProcessGroup>,
        /// Simulates a resident harness that exited on its own.
        exited: bool,
    }

    #[async_trait::async_trait]
    impl RunningProcess for TestHarnessProcess {
        fn id(&self) -> String {
            "test-acp-harness".into()
        }

        fn take_stdout(&mut self) -> Option<Box<dyn ProcessOutput>> {
            None
        }

        fn take_stderr(&mut self) -> Option<Box<dyn ProcessOutput>> {
            None
        }

        async fn write_stdin(&mut self, _data: &[u8]) -> Result<()> {
            Ok(())
        }

        async fn wait(&mut self) -> Result<RunningProcessExitStatus> {
            Ok(RunningProcessExitStatus::new(Some(0), None))
        }

        async fn try_status(&mut self) -> Result<Option<RunningProcessExitStatus>> {
            Ok(self
                .exited
                .then(|| RunningProcessExitStatus::new(Some(0), None)))
        }

        async fn stop(&mut self, signal: StopSignal) -> Result<()> {
            if signal == StopSignal::Graceful {
                self.group.graceful_stops.fetch_add(1, Ordering::SeqCst);
            }
            self.group.empty.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    fn acp_continuity_runtime() -> (tempfile::TempDir, tempfile::TempDir, RuntimeHandle) {
        let home = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let runtime = RuntimeHandle::new(
            "default",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();
        (home, workspace, runtime)
    }

    async fn install_test_peer(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
    ) -> Arc<TestPeerLog> {
        install_test_peer_with(runtime, config, 0).await
    }

    /// Install a mock peer whose first `exited_processes` harness spawns report
    /// a dead process, simulating a resident harness that exited on its own.
    async fn install_test_peer_with(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
        exited_processes: usize,
    ) -> Arc<TestPeerLog> {
        install_test_peer_with_gates(runtime, config, exited_processes, None).await
    }

    #[derive(Default)]
    struct TestPromptGates {
        finish_tool: tokio::sync::Notify,
        finish_prompt: tokio::sync::Notify,
    }

    async fn install_test_peer_with_gates(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
        exited_processes: usize,
        gates: Option<Arc<TestPromptGates>>,
    ) -> Arc<TestPeerLog> {
        install_test_peer_full(runtime, config, exited_processes, gates, None, false).await
    }

    async fn install_test_peer_with_system_prompt(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
        system_prompt_capability: Option<Value>,
    ) -> Arc<TestPeerLog> {
        install_test_peer_full(runtime, config, 0, None, system_prompt_capability, false).await
    }

    async fn install_test_peer_with_image_cap(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
        exited_processes: usize,
        gates: Option<Arc<TestPromptGates>>,
        prompt_image_cap: bool,
    ) -> Arc<TestPeerLog> {
        install_test_peer_full(
            runtime,
            config,
            exited_processes,
            gates,
            None,
            prompt_image_cap,
        )
        .await
    }

    async fn install_test_peer_full(
        runtime: &RuntimeHandle,
        config: TestPeerConfig,
        exited_processes: usize,
        gates: Option<Arc<TestPromptGates>>,
        system_prompt_capability: Option<Value>,
        prompt_image_cap: bool,
    ) -> Arc<TestPeerLog> {
        let log = Arc::new(TestPeerLog::default());
        let factory_log = Arc::clone(&log);
        let config = Arc::new(config);
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        runtime
            .install_acp_test_harness(Arc::new(move |handler, env| {
                factory_log
                    .state
                    .lock()
                    .unwrap()
                    .spawn_envs
                    .push(env.into_iter().collect());
                let (client_io, server_io) = tokio::io::duplex(64 * 1024);
                tokio::spawn(run_test_peer(
                    server_io,
                    Arc::clone(&config),
                    Arc::clone(&factory_log),
                    gates.clone(),
                    system_prompt_capability.clone(),
                    prompt_image_cap,
                ));
                let client = AcpClient::new(client_io, handler);
                let client = if matches!(config.model_behavior, TestPeerModelBehavior::ModelTimeout)
                {
                    client.with_request_timeout(Duration::from_secs(1))
                } else {
                    client
                };
                let client = Arc::new(client);
                let group = Arc::new(TestProcessGroup::default());
                let spawn_index = spawns.fetch_add(1, Ordering::SeqCst);
                let process: Arc<tokio::sync::Mutex<Box<dyn RunningProcess>>> =
                    Arc::new(tokio::sync::Mutex::new(Box::new(TestHarnessProcess {
                        group: Arc::clone(&group),
                        exited: spawn_index < exited_processes,
                    })));
                AcpTestHarness {
                    client,
                    process,
                    group: Some(group),
                }
            }))
            .await;
        log
    }

    async fn write_peer_frame(writer: &mut (impl AsyncWriteExt + Unpin), frame: Frame) {
        let mut line = frame.to_line().expect("frame line");
        line.push('\n');
        writer.write_all(line.as_bytes()).await.unwrap();
        writer.flush().await.unwrap();
    }

    fn param_session_id(params: &Option<Value>) -> String {
        params
            .as_ref()
            .and_then(|params| params.get("sessionId"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn prompt_text(params: &Option<Value>) -> String {
        params
            .as_ref()
            .and_then(|params| params.get("prompt"))
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    }

    async fn run_test_peer(
        stream: tokio::io::DuplexStream,
        config: Arc<TestPeerConfig>,
        log: Arc<TestPeerLog>,
        gates: Option<Arc<TestPromptGates>>,
        system_prompt_capability: Option<Value>,
        prompt_image_cap: bool,
    ) {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut lines = BufReader::new(read_half).lines();
        while let Some(line) = lines.next_line().await.expect("mock peer read") {
            if line.trim().is_empty() {
                continue;
            }
            let frame = Frame::parse(&line).expect("mock peer frame");
            let Frame::Request { id, method, params } = frame else {
                continue;
            };
            {
                let mut state = log.state.lock().unwrap();
                state.methods.push(method.clone());
                if matches!(
                    method.as_str(),
                    "session/new" | "session/load" | "session/resume"
                ) {
                    state.session_meta.push((
                        method.clone(),
                        params
                            .as_ref()
                            .and_then(|value| value.get("_meta"))
                            .cloned()
                            .unwrap_or_default(),
                    ));
                }
            }
            match method.as_str() {
                "initialize" => {
                    log.state.lock().unwrap().handshakes += 1;
                    let mut session_caps = if config.supports_resume {
                        json!({ "resume": {} })
                    } else {
                        json!({})
                    };
                    if let Some(system_prompt) = &system_prompt_capability {
                        session_caps["systemPrompt"] = system_prompt.clone();
                    }
                    let capabilities = json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": config.supports_load,
                            "promptCapabilities": {
                                "image": prompt_image_cap,
                            },
                            "sessionCapabilities": session_caps,
                        },
                        "authMethods": [],
                    });
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: capabilities,
                        },
                    )
                    .await;
                }
                "session/new" => {
                    let system_prompt = params
                        .as_ref()
                        .and_then(|value| value.get("systemPrompt"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let session_id = {
                        let mut state = log.state.lock().unwrap();
                        let next = TEST_PEER_SESSION_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
                        let session_id = format!("s{next}");
                        state.new_sessions.push(session_id.clone());
                        state.new_session_system_prompts.push(system_prompt);
                        session_id
                    };
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: config.model_behavior.session_info(&session_id, &params),
                        },
                    )
                    .await;
                }
                "session/resume" => {
                    let requested = param_session_id(&params);
                    log.state
                        .lock()
                        .unwrap()
                        .resumed_sessions
                        .push(requested.clone());
                    let reply = if config.resume_missing {
                        Frame::Error {
                            id,
                            error: holon_acp::RpcError {
                                code: -32002,
                                message: "session not found".into(),
                                data: None,
                            },
                        }
                    } else {
                        Frame::Response {
                            id,
                            result: if matches!(
                                config.model_behavior,
                                TestPeerModelBehavior::Legacy
                            ) {
                                json!({})
                            } else {
                                config.model_behavior.session_info(&requested, &params)
                            },
                        }
                    };
                    write_peer_frame(&mut write_half, reply).await;
                }
                "session/load" => {
                    let requested = param_session_id(&params);
                    log.state
                        .lock()
                        .unwrap()
                        .resumed_sessions
                        .push(requested.clone());
                    // Replay history the client must drain without re-writing
                    // it to the Holon ledger.
                    write_peer_frame(
                        &mut write_half,
                        Frame::Notification {
                            method: "session/update".into(),
                            params: Some(json!({
                                "sessionId": requested,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": "replayed" },
                                },
                            })),
                        },
                    )
                    .await;
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: if matches!(
                                config.model_behavior,
                                TestPeerModelBehavior::Legacy
                            ) {
                                Value::Null
                            } else {
                                config.model_behavior.session_info(&requested, &params)
                            },
                        },
                    )
                    .await;
                }
                "session/set_model"
                    if matches!(config.model_behavior, TestPeerModelBehavior::Legacy) =>
                {
                    assert!(!param_session_id(&params).is_empty());
                    let model = params.as_ref().and_then(|params| params.get("modelId"));
                    let response = match model.and_then(Value::as_str) {
                        Some("paused-model") => {
                            log.model_attempt_started.notify_one();
                            log.release_model_attempt.notified().await;
                            Frame::Response {
                                id,
                                result: json!({"currentModelId": "paused-model"}),
                            }
                        }
                        Some("selected-model" | "reloaded-model") => Frame::Response {
                            id,
                            result: json!({}),
                        },
                        _ => Frame::Error {
                            id,
                            error: holon_acp::RpcError::new(
                                -32602,
                                "unknown model; run agy models",
                            ),
                        },
                    };
                    write_peer_frame(&mut write_half, response).await;
                }
                "session/set_model"
                    if matches!(config.model_behavior, TestPeerModelBehavior::ModelTimeout) =>
                {
                    // Keep the connection alive without replying to this request.
                }
                "session/set_config_option"
                    if matches!(
                        config.model_behavior,
                        TestPeerModelBehavior::Modern | TestPeerModelBehavior::ModernWithThinking
                    ) =>
                {
                    assert!(!param_session_id(&params).is_empty());
                    let params = params.unwrap();
                    let config_id = params["configId"].as_str().unwrap_or("").to_owned();
                    let value = params["value"].as_str().unwrap_or("").to_owned();
                    log.state
                        .lock()
                        .unwrap()
                        .config_option_calls
                        .push((config_id.clone(), value.clone()));
                    if matches!(
                        config.model_behavior,
                        TestPeerModelBehavior::ModernWithThinking
                    ) {
                        let (next_model, next_thinking) = {
                            let mut state = log.state.lock().unwrap();
                            // Track the peer's active model/thinking pair in spawn_envs
                            // sentinel or derive from prior config_option_calls.
                            let mut current_model = "gemini-4-neon".to_string();
                            let mut current_thinking = "high".to_string();
                            for (cid, val) in &state.config_option_calls {
                                if cid == "model"
                                    && matches!(
                                        val.as_str(),
                                        "gemini-4-neon"
                                            | "claude-opus-5-5"
                                            | "gemini-pro-orchestrator"
                                    )
                                {
                                    current_model = val.clone();
                                    if current_model == "claude-opus-5-5"
                                        && current_thinking == "xhigh"
                                    {
                                        current_thinking = "high".to_string();
                                    }
                                } else if cid == "thought_level" {
                                    let allowed: &[&str] = match current_model.as_str() {
                                        "gemini-pro-orchestrator" => &[],
                                        "claude-opus-5-5" => &["low", "medium", "high"],
                                        _ => &["low", "medium", "high", "xhigh"],
                                    };
                                    if allowed.contains(&val.as_str()) {
                                        current_thinking = val.clone();
                                    }
                                }
                            }
                            let _ = &mut state;
                            (current_model, current_thinking)
                        };
                        let options = TestPeerModelBehavior::modern_with_thinking_options(
                            &next_model,
                            Some(&next_thinking),
                        );
                        write_peer_frame(
                            &mut write_half,
                            Frame::Response {
                                id,
                                result: json!({"configOptions": options}),
                            },
                        )
                        .await;
                        continue;
                    }
                    assert_eq!(config_id, "test-model-option");
                    let mut option = json!({
                        "type": "select", "id": "test-model-option",
                        "options": [
                            {"value": "harness-default", "name": "Harness default"},
                            {"value": "selected-model", "name": "Selected model"}
                        ]
                    });
                    match value.as_str() {
                        "selected-model" => option["currentValue"] = json!("selected-model"),
                        "mismatch-model" => option["currentValue"] = json!("harness-default"),
                        "no-echo-model" => {}
                        other => panic!("unexpected model fixture: {other:?}"),
                    }
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: json!({"configOptions": [option]}),
                        },
                    )
                    .await;
                }
                "session/prompt" => {
                    if let Some(error) = config.prompt_error.clone() {
                        write_peer_frame(&mut write_half, Frame::Error { id, error }).await;
                        continue;
                    }
                    let session_id = param_session_id(&params);
                    let text = prompt_text(&params);
                    let blocks = params
                        .as_ref()
                        .and_then(|value| value.get("prompt"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let round = {
                        let mut state = log.state.lock().unwrap();
                        state.prompts.push((session_id.clone(), text));
                        state.prompt_blocks.push(blocks);
                        state.prompts.len()
                    };
                    write_peer_frame(
                        &mut write_half,
                        Frame::Notification {
                            method: "session/update".into(),
                            params: Some(json!({
                                "sessionId": session_id,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": {
                                        "type": "text",
                                        "text": format!("round {round}"),
                                    },
                                },
                            })),
                        },
                    )
                    .await;
                    if let Some(gates) = &gates {
                        for update in [
                            json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "content": {"type": "text", "text": "PRIVATE_THOUGHT"},
                            }),
                            json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": "PRIVATE_CALL_ID",
                                "title": "PRIVATE_TITLE",
                                "kind": "execute",
                                "status": "in_progress",
                                "rawInput": {"secret": "PRIVATE_INPUT"},
                            }),
                            json!({
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": "PRIVATE_CALL_ID",
                                "status": "completed",
                                "rawOutput": {"secret": "PRIVATE_OUTPUT"},
                            }),
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": " finished."},
                            }),
                        ] {
                            match update["sessionUpdate"].as_str() {
                                Some("tool_call_update") => gates.finish_tool.notified().await,
                                Some("agent_message_chunk") => gates.finish_prompt.notified().await,
                                _ => {}
                            }
                            write_peer_frame(
                                &mut write_half,
                                Frame::Notification {
                                    method: "session/update".into(),
                                    params: Some(json!({
                                        "sessionId": session_id,
                                        "update": update,
                                    })),
                                },
                            )
                            .await;
                        }
                    }
                    write_peer_frame(
                        &mut write_half,
                        Frame::Response {
                            id,
                            result: json!({ "stopReason": "end_turn" }),
                        },
                    )
                    .await;
                }
                other => {
                    write_peer_frame(
                        &mut write_half,
                        Frame::Error {
                            id,
                            error: holon_acp::RpcError {
                                code: -32601,
                                message: format!("unsupported method {other}"),
                                data: None,
                            },
                        },
                    )
                    .await;
                }
            }
        }
    }

    fn antigravity_binding() -> AcpDriverBinding {
        AcpDriverBinding {
            profile: holon_acp::antigravity::NAME.into(),
            role: None,
        }
    }

    #[tokio::test]
    async fn acp_conversation_progress_precedes_one_final_result() {
        use crate::domain::conversation::{
            ConversationActivity, ConversationChange, ExecutionState,
        };
        use crate::types::{
            AdmissionContext, AgentExecutionDriver, AgentExecutionDriverKind, ControlAction,
            MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin,
            Priority,
        };

        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let gates = Arc::new(TestPromptGates::default());
        install_test_peer_with_gates(&runtime, TestPeerConfig::default(), 0, Some(gates.clone()))
            .await;
        runtime
            .apply_execution_driver(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: Some(holon_acp::antigravity::NAME.into()),
                role: None,
            })
            .await
            .unwrap();
        runtime
            .enqueue(
                MessageEnvelope::new(
                    "default",
                    MessageKind::OperatorPrompt,
                    MessageOrigin::Operator {
                        actor_id: Some("control".into()),
                        actor_display_name: None,
                    },
                    AuthorityClass::OperatorInstruction,
                    Priority::Normal,
                    MessageBody::Text {
                        text: "Check progress".into(),
                    },
                )
                .with_admission(
                    MessageDeliverySurface::HttpControlPrompt,
                    AdmissionContext::ControlAuthenticated,
                ),
            )
            .await
            .unwrap();
        let conversation = runtime.runtime_db().conversation();
        let snapshot = || {
            conversation
                .summary_snapshot("default", 10, None, "test", "public")
                .unwrap()
                .unwrap()
        };
        let before = snapshot().snapshot_cursor;
        let runner = tokio::spawn(runtime.clone().run());
        let read = |after: &str| {
            conversation
                .change_batch("default", Some(after), 256, 64, "test", "public")
                .unwrap()
                .unwrap()
        };
        let active = || {
            let turn = snapshot().value.active_turns.into_iter().next().unwrap();
            assert!(matches!(turn.execution, ExecutionState::Active));
            assert!(turn.brief_ids.is_empty());
            assert!(runtime.storage().read_recent_briefs(10).unwrap().is_empty());
            turn.turn_id
        };
        let tool = |changes: &[ConversationChange]| {
            changes.iter().find_map(|change| match change {
                ConversationChange::ActivityUpsert {
                    activity: ConversationActivity::Tool(item),
                    ..
                } => Some(item.clone()),
                _ => None,
            })
        };
        let tick = || tokio::time::sleep(Duration::from_millis(10));
        let (started, assistant_key, start_checkpoint) =
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let batch = read(&before);
                    let assistant = batch.changes.iter().find_map(|change| match change {
                        ConversationChange::ActivityUpsert {
                            activity: ConversationActivity::Assistant(item),
                            ..
                        } if item.summary == "round 1" => Some(item.key.clone()),
                        _ => None,
                    });
                    if let (Some(started), Some(assistant_key)) = (tool(&batch.changes), assistant)
                    {
                        return (started, assistant_key, batch.checkpoint);
                    }
                    tick().await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "assistant text and tool start must be visible while the prompt is blocked; changes: {:?}",
                    read(&before).changes,
                )
            });
        assert_eq!(started.summary, "ACP tool (execute) · deferred");
        let turn_id = active();

        // Advance wall clock briefly so terminal duration_ms is observably non-zero.
        tokio::time::sleep(Duration::from_millis(15)).await;
        gates.finish_tool.notify_one();
        let (completed, tool_checkpoint) = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let batch = read(&start_checkpoint);
                if let Some(completed) =
                    tool(&batch.changes).filter(|item| item.revision > started.revision)
                {
                    return (completed, batch.checkpoint);
                }
                tick().await;
            }
        })
        .await
        .expect("tool completion must be visible while the prompt is still blocked");
        assert_eq!(completed.summary, "ACP tool (execute) · success");
        assert_eq!(completed.key, started.key);
        assert!(completed.revision > started.revision);
        assert_eq!(active(), turn_id);
        assert!(!serde_json::to_string(&read(&before).changes)
            .unwrap()
            .contains("PRIVATE_"));

        gates.finish_prompt.notify_one();
        let settled = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let turn = runtime
                    .storage()
                    .read_turn_by_id(&turn_id)
                    .unwrap()
                    .unwrap();
                if turn.terminal.is_some() && !turn.produced_brief_ids.is_empty() {
                    break turn;
                }
                tick().await;
            }
        })
        .await
        .expect("the final response must settle the existing turn");
        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs.len(), 1);
        assert_eq!(settled.produced_brief_ids, [briefs[0].id.clone()]);
        assert_eq!(briefs[0].text, "round 1 finished.");
        let final_batch = read(&tool_checkpoint);
        assert!(tool(&final_batch.changes).is_none());
        // The stream invalidates detail after settlement instead of sending
        // the terminal activity page inline.
        assert!(final_batch.changes.iter().any(|change| matches!(
            change,
            ConversationChange::DetailInvalidated { turn_id: id, .. } if id == &turn_id
        )));
        let detail = conversation
            .activities("default", &turn_id, 64, None, None)
            .unwrap()
            .unwrap();
        let assistant: Vec<_> = detail
            .activities
            .iter()
            .filter_map(|activity| match activity {
                ConversationActivity::Assistant(item) => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(assistant.len(), 1);
        assert_eq!(assistant[0].key, assistant_key);
        assert!(assistant[0].summary.contains("finished."));
        let tools: Vec<_> = detail
            .activities
            .iter()
            .filter_map(|activity| match activity {
                ConversationActivity::Tool(item) => Some(item),
                _ => None,
            })
            .collect();
        assert_eq!(tools, [&completed]);
        assert!(!serde_json::to_string(&detail)
            .unwrap()
            .contains("PRIVATE_THOUGHT"));
        assert!(!briefs[0].text.contains("PRIVATE_THOUGHT"));

        let persisted_tools = runtime
            .runtime_db()
            .evidence()
            .tool_executions_for_turn("default", &turn_id)
            .unwrap();
        assert_eq!(persisted_tools.len(), 1);
        assert_eq!(persisted_tools[0].summary, "PRIVATE_TITLE");
        assert_eq!(persisted_tools[0].input, json!({"secret": "PRIVATE_INPUT"}));
        assert_eq!(
            persisted_tools[0].output,
            json!({"secret": "PRIVATE_OUTPUT"})
        );
        assert!(
            persisted_tools[0].duration_ms > 0,
            "terminal ACP tool execution must compute duration_ms"
        );
        runtime.control(ControlAction::Stop).await.unwrap();
        runner.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn acp_live_progress_falls_back_to_tool_name_and_bounds_large_payloads() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let turn = AcpTurnMetadata::resolve(
            Some("turn-acp-tools"),
            1,
            None,
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .unwrap();
        let mut live = AcpLiveProgress::new("default", "sess-tools", &turn);

        // 1. Missing title with explicit payload toolName falls back to toolName,
        // and oversized rawInput is bounded rather than dropped or overflowing.
        let large_text = "x".repeat(ACP_TOOL_PAYLOAD_MAX_BYTES + 2048);
        let mut extra = Map::new();
        extra.insert("toolName".into(), json!("read_file"));
        assert!(live
            .record(
                &runtime,
                &turn,
                &SessionUpdate::ToolCall {
                    tool_call: ToolCall {
                        tool_call_id: "call-1".into(),
                        title: Some("   ".into()),
                        kind: Some("read".into()),
                        status: Some(ToolCallStatus::InProgress),
                        raw_input: Some(json!({ "blob": large_text })),
                        extra,
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap());

        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(live
            .record(
                &runtime,
                &turn,
                &SessionUpdate::ToolCallUpdate {
                    tool_call_update: ToolCallUpdate {
                        tool_call_id: "call-1".into(),
                        title: Some("Read README.md".into()),
                        status: Some(ToolCallStatus::Completed),
                        content: Some(json!({ "lines": 42 })),
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap());

        // 2. Missing both title and payload toolName falls back to `ACP tool (<kind>)`.
        assert!(live
            .record(
                &runtime,
                &turn,
                &SessionUpdate::ToolCall {
                    tool_call: ToolCall {
                        tool_call_id: "call-2".into(),
                        title: None,
                        kind: Some("execute".into()),
                        status: Some(ToolCallStatus::Completed),
                        raw_input: Some(json!({ "cmd": "ls" })),
                        raw_output: Some(json!({ "stdout": "ok" })),
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap());

        let persisted = runtime
            .runtime_db()
            .evidence()
            .tool_executions_for_turn("default", &turn.turn_id)
            .unwrap();
        assert_eq!(persisted.len(), 2);

        let first = persisted
            .iter()
            .find(|record| record.tool_name == "ACP tool (read)")
            .expect("read tool");
        assert_eq!(first.summary, "Read README.md");
        assert_eq!(first.input["truncated"], json!(true));
        assert!(
            first.input["original_bytes"].as_u64().unwrap() > ACP_TOOL_PAYLOAD_MAX_BYTES as u64
        );
        assert_eq!(first.output, json!({ "lines": 42 }));
        assert!(first.duration_ms > 0);

        let second = persisted
            .iter()
            .find(|record| record.tool_name == "ACP tool (execute)")
            .expect("execute tool");
        assert_eq!(second.summary, "ACP tool (execute)");
        assert_ne!(second.summary, "Tool observed via ACP");
        assert_eq!(second.input, json!({ "cmd": "ls" }));
        assert_eq!(second.output, json!({ "stdout": "ok" }));
    }

    async fn turn(runtime: &RuntimeHandle, execution: &EffectiveExecution, prompt: &str) -> String {
        turn_with_authority(
            runtime,
            execution,
            prompt,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await
    }

    async fn turn_with_authority(
        runtime: &RuntimeHandle,
        execution: &EffectiveExecution,
        prompt: &str,
        authority_class: crate::types::AuthorityClass,
    ) -> String {
        let agent_id = runtime.agent_id().await.expect("agent id");
        let turn =
            AcpTurnMetadata::resolve(Some("turn-acp-test"), 0, None, None, None, authority_class)
                .expect("turn metadata");
        runtime
            .run_acp_turn(
                &agent_id,
                prompt,
                &[],
                execution,
                &antigravity_binding(),
                &turn,
                CancellationToken::new(),
            )
            .await
            .expect("ACP turn")
            .text
    }

    fn acp_config(
        disable_telemetry: Option<bool>,
        dangerously_skip_permissions: Option<bool>,
    ) -> crate::config::AcpConfigFile {
        let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
        overrides.disable_telemetry = disable_telemetry;
        overrides.dangerously_skip_permissions = dangerously_skip_permissions;
        let mut config = crate::config::AcpConfigFile::default();
        config
            .profiles
            .insert(holon_acp::antigravity::NAME.to_string(), overrides);
        config
    }

    fn acp_config_with_mode(
        permission_mode: &str,
        dangerously_skip_permissions: Option<bool>,
    ) -> crate::config::AcpConfigFile {
        let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
        overrides.permission_mode = Some(permission_mode.to_string());
        overrides.dangerously_skip_permissions = dangerously_skip_permissions;
        let mut config = crate::config::AcpConfigFile::default();
        config
            .profiles
            .insert(holon_acp::antigravity::NAME.to_string(), overrides);
        config
    }

    // --- spawn_harness exclusive-environment integration (#4937 AC2) ---

    /// Host keys simulating a polluted `holon serve` environment.
    const HARNESS_HOST_POLLUTION: &[&str] = &[
        "HOLON_AGENT_ID",
        "HOLON_AGENT_HOME",
        "HOLON_CALLER_AGENT_ID",
        "HOLON_CALLER_SOURCE_TURN_ID",
        "HOLON_CALLER_SOURCE_TASK_ID",
        "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
        "HOLON_CALLER_SOURCE_ACTIVATION_ID",
        "HOLON_CALLER_AUTHORITY_CLASS",
        "HOLON_CONTROL_TOKEN",
        "HOLON_CONTROL_AUTH_MODE",
        "HOLON_EXTERNAL_TRIGGER_URL",
        "HOLON_EXTERNAL_TRIGGER_SCOPE",
        "HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE",
        "HOLON_RUNTIME",
        "NON_ALLOWLIST_MARKER",
    ];

    struct HarnessEnvGuard {
        snapshots: Vec<(String, Option<std::ffi::OsString>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    /// Pollutes the host environment with the full set of `HOLON_*` keys a
    /// long-lived `holon serve` process may carry, restoring originals on drop.
    /// Uses the crate-wide env lock so other env-mutating tests cannot
    /// observe this pollution concurrently.
    fn pollute_harness_host_env() -> HarnessEnvGuard {
        let lock = crate::test_env::lock_env();
        let mut snapshots = Vec::new();
        for key in HARNESS_HOST_POLLUTION {
            snapshots.push((key.to_string(), std::env::var_os(key)));
            std::env::set_var(key, "host-polluted");
        }
        HarnessEnvGuard {
            snapshots,
            _lock: lock,
        }
    }

    impl Drop for HarnessEnvGuard {
        fn drop(&mut self) {
            for (key, original) in &self.snapshots {
                match original {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[tokio::test]
    async fn spawn_harness_runs_with_exclusive_allowlisted_environment() {
        let (home, workspace) = (tempdir().unwrap(), tempdir().unwrap());
        let runtime = RuntimeHandle::new(
            "agent-a",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();
        let dir = tempdir().unwrap();
        let exec = execution(dir.path(), true);

        // A stand-in harness that dumps its own environment to a file. It
        // never speaks the ACP protocol; spawn_harness only launches the
        // process and bridges stdio, so the dump is observable after exit.
        let env_out = dir.path().join("harness-env.txt");
        let script = dir.path().join("mock-harness.sh");
        std::fs::write(&script, "#!/bin/sh\nenv > \"$MOCK_HARNESS_ENV_OUT\"\n")
            .expect("write mock harness");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod mock harness");
        }

        let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
        overrides.program = Some(script.to_string_lossy().into_owned());
        let mut profile_env = std::collections::BTreeMap::new();
        profile_env.insert(
            "MOCK_HARNESS_ENV_OUT".to_string(),
            env_out.to_string_lossy().into_owned(),
        );
        // Even a profile-level HOLON_* override must not leak forbidden secrets
        // or spoof caller identity.
        profile_env.insert(
            "HOLON_CONTROL_TOKEN".to_string(),
            "profile-sneak".to_string(),
        );
        profile_env.insert("HOLON_AGENT_ID".to_string(), "spoofed-agent".to_string());
        overrides.env = Some(profile_env);
        let mut config = crate::config::AcpConfigFile::default();
        config
            .profiles
            .insert(holon_acp::antigravity::NAME.to_string(), overrides);

        let _guard = pollute_harness_host_env();

        let profile = resolve_profile(&config, &antigravity_binding(), &exec).expect("profile");
        let gate = Arc::new(unattended_gate(&exec));
        let control_env = runtime
            .resolve_acp_control_env("agent-a", crate::types::AuthorityClass::OperatorInstruction)
            .await
            .expect("resolve control env without trigger");
        let spawned = spawn_harness(&runtime, &profile, &exec, gate.clone(), &control_env)
            .await
            .expect("spawned harness");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !env_out.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "mock harness never dumped its environment"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = spawned.process.lock().await.wait().await;

        let parse_dump = |path: &std::path::Path| -> std::collections::BTreeMap<String, String> {
            std::fs::read_to_string(path)
                .expect("harness env dump")
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect()
        };
        let seen = parse_dump(&env_out);

        assert_eq!(seen.get("HOLON_RUNTIME").map(String::as_str), Some("1"));
        assert_eq!(
            seen.get("HOLON_HOME").map(String::as_str),
            Some(home.path().to_string_lossy().as_ref())
        );
        assert_eq!(
            seen.get("HOLON_AGENT_ID").map(String::as_str),
            Some("agent-a")
        );
        assert_eq!(
            seen.get("HOLON_AGENT_HOME").map(String::as_str),
            Some(runtime.agent_home().to_string_lossy().as_ref())
        );
        assert_eq!(
            seen.get("HOLON_CALLER_AGENT_ID").map(String::as_str),
            Some("agent-a")
        );
        assert_eq!(
            seen.get("HOLON_CALLER_AUTHORITY_CLASS").map(String::as_str),
            Some("operator_instruction")
        );
        assert!(
            !seen.contains_key("HOLON_EXTERNAL_TRIGGER_URL"),
            "missing default trigger must not inject HOLON_EXTERNAL_TRIGGER_URL: {seen:?}"
        );
        assert!(
            runtime.latest_external_triggers().await.unwrap().is_empty(),
            "spawn_harness must not implicitly create an external trigger"
        );
        for forbidden in [
            "HOLON_CONTROL_TOKEN",
            "HOLON_CONTROL_AUTH_MODE",
            "HOLON_EXTERNAL_TRIGGER_SCOPE",
            "HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE",
            "HOLON_CALLER_SOURCE_TURN_ID",
            "HOLON_CALLER_SOURCE_TASK_ID",
            "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
            "HOLON_CALLER_SOURCE_ACTIVATION_ID",
            "NON_ALLOWLIST_MARKER",
        ] {
            assert!(
                !seen.contains_key(forbidden),
                "forbidden host/profile key `{forbidden}` leaked: {seen:?}"
            );
        }
        for (key, value) in &seen {
            assert_ne!(
                value, "host-polluted",
                "host pollution value leaked under `{key}`: {seen:?}"
            );
            assert_ne!(
                value, "profile-sneak",
                "profile-forged HOLON_CONTROL_TOKEN leaked under `{key}`: {seen:?}"
            );
            assert_ne!(
                value, "spoofed-agent",
                "profile-forged HOLON_AGENT_ID leaked under `{key}`: {seen:?}"
            );
        }
        assert!(
            seen.contains_key("PATH"),
            "allowlisted PATH missing from harness environment: {seen:?}"
        );
        assert_eq!(
            seen.get("MOCK_HARNESS_ENV_OUT").map(String::as_str),
            Some(env_out.to_string_lossy().as_ref()),
            "profile env override missing: {seen:?}"
        );

        // Once the agent has an active default external trigger, spawn_harness
        // injects its exact URL without leaking scope or delivery-mode keys.
        let trigger = runtime
            .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
            .await
            .expect("create default trigger");
        std::fs::remove_file(&env_out).unwrap();
        let control_env_with_trigger = runtime
            .resolve_acp_control_env("agent-a", crate::types::AuthorityClass::IntegrationSignal)
            .await
            .expect("resolve control env with trigger");
        let spawned = spawn_harness(&runtime, &profile, &exec, gate, &control_env_with_trigger)
            .await
            .expect("spawned harness with trigger");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !env_out.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "mock harness never dumped its second environment"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = spawned.process.lock().await.wait().await;
        let seen_with_trigger = parse_dump(&env_out);
        assert_eq!(
            seen_with_trigger
                .get("HOLON_EXTERNAL_TRIGGER_URL")
                .map(String::as_str),
            Some(trigger.trigger_url.as_str())
        );
        assert_eq!(
            seen_with_trigger
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("integration_signal")
        );
        assert!(!seen_with_trigger.contains_key("HOLON_EXTERNAL_TRIGGER_SCOPE"));
        assert!(!seen_with_trigger.contains_key("HOLON_EXTERNAL_TRIGGER_DELIVERY_MODE"));
        assert!(!seen_with_trigger.contains_key("HOLON_CONTROL_TOKEN"));

        // Non-HOLON Unicode env keys whose 6th byte falls inside a multibyte char must not panic.
        assert!(!is_holon_env_key("ABCDEé"));
        assert!(is_holon_env_key("holon_agent_id"));
        assert!(is_holon_env_key("HOLON_CONTROL_TOKEN"));

        // Empty or whitespace-only deployment env values must be omitted rather than
        // injected as blank overrides.
        let env_with_blanks = AcpControlEnv {
            agent_id: "agent-a".to_string(),
            agent_home: runtime.agent_home().to_path_buf(),
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            external_trigger_url: None,
            deployment_env: vec![
                (
                    "HOLON_HOME".to_string(),
                    home.path().to_string_lossy().into_owned(),
                ),
                ("HOLON_SOCKET_PATH".to_string(), String::new()),
                ("HOLON_HTTP_ADDR".to_string(), "   ".to_string()),
            ],
        };
        let pairs: std::collections::BTreeMap<String, String> = env_with_blanks
            .to_env_pairs()
            .expect("env pairs")
            .into_iter()
            .collect();
        assert!(pairs.contains_key("HOLON_HOME"));
        assert!(!pairs.contains_key("HOLON_SOCKET_PATH"));
        assert!(!pairs.contains_key("HOLON_HTTP_ADDR"));
    }

    #[tokio::test]
    async fn resident_session_rebuilds_when_authority_class_or_default_trigger_changes() {
        let (home, workspace) = (tempdir().unwrap(), tempdir().unwrap());
        let runtime = RuntimeHandle::new(
            "agent-a",
            home.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            Arc::new(StubProvider::new("done")),
            "default".into(),
            ContextConfig::default(),
        )
        .unwrap();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        // Turns 1 & 2 share identical authority_class and absent trigger -> reuse resident.
        turn_with_authority(
            &runtime,
            &exec,
            "turn-1",
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await;
        turn_with_authority(
            &runtime,
            &exec,
            "turn-2",
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .await;
        assert_eq!(peer.handshakes(), 1);
        let envs = peer.spawn_envs();
        assert_eq!(envs.len(), 1);
        assert_eq!(
            envs[0]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("operator_instruction")
        );
        assert!(!envs[0].contains_key("HOLON_EXTERNAL_TRIGGER_URL"));

        // Turn 3 drops authority to ExternalEvidence -> rebuild resident and resume session.
        turn_with_authority(
            &runtime,
            &exec,
            "turn-3",
            crate::types::AuthorityClass::ExternalEvidence,
        )
        .await;
        assert_eq!(peer.handshakes(), 2);
        assert_eq!(peer.method_count("session/resume"), 1);
        let envs = peer.spawn_envs();
        assert_eq!(
            envs[1]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("external_evidence")
        );

        // Creating a default external trigger -> rebuild resident with the new URL.
        let trigger_1 = runtime
            .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
            .await
            .expect("create default trigger");
        turn_with_authority(
            &runtime,
            &exec,
            "turn-4",
            crate::types::AuthorityClass::ExternalEvidence,
        )
        .await;
        assert_eq!(peer.handshakes(), 3);
        assert_eq!(peer.method_count("session/resume"), 2);
        let envs = peer.spawn_envs();
        assert_eq!(
            envs[2]
                .get("HOLON_EXTERNAL_TRIGGER_URL")
                .map(String::as_str),
            Some(trigger_1.trigger_url.as_str())
        );

        // Rotating the default external trigger -> rebuild resident with the rotated URL.
        let trigger_2 = runtime
            .reset_external_trigger()
            .await
            .expect("rotate default trigger");
        assert_ne!(trigger_1.trigger_url, trigger_2.trigger_url);
        turn_with_authority(
            &runtime,
            &exec,
            "turn-5",
            crate::types::AuthorityClass::ExternalEvidence,
        )
        .await;
        assert_eq!(peer.handshakes(), 4);
        assert_eq!(peer.method_count("session/resume"), 3);
        let envs = peer.spawn_envs();
        assert_eq!(
            envs[3]
                .get("HOLON_EXTERNAL_TRIGGER_URL")
                .map(String::as_str),
            Some(trigger_2.trigger_url.as_str())
        );

        // Revoking the default external trigger -> rebuild resident and remove the URL.
        runtime
            .revoke_external_trigger(&trigger_2.external_trigger_id)
            .await
            .expect("revoke default trigger");
        turn_with_authority(
            &runtime,
            &exec,
            "turn-6",
            crate::types::AuthorityClass::ExternalEvidence,
        )
        .await;
        assert_eq!(peer.handshakes(), 5);
        assert_eq!(peer.method_count("session/resume"), 4);
        let envs = peer.spawn_envs();
        assert!(!envs[4].contains_key("HOLON_EXTERNAL_TRIGGER_URL"));
    }

    #[tokio::test]
    async fn acp_dispatch_injects_effective_authority_for_self_enqueued_followup_vs_operator_prompt(
    ) {
        use crate::runtime::LoopControlOptions;
        use crate::types::{
            AdmissionContext, AgentExecutionDriver, AgentExecutionDriverKind, AuthorityClass,
            MessageBody, MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin,
            Priority, TOOL_ENQUEUE_SUBSYSTEM,
        };

        let make_operator_prompt = |text: &str| {
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("operator-1".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: text.to_string(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            )
        };

        let make_self_enqueued_followup = |text: &str| {
            let message = MessageEnvelope::new(
                "default",
                MessageKind::InternalFollowup,
                MessageOrigin::System {
                    subsystem: TOOL_ENQUEUE_SUBSYSTEM.into(),
                },
                AuthorityClass::OperatorInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: text.to_string(),
                },
            )
            .with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            );
            assert_eq!(message.authority_class, AuthorityClass::OperatorInstruction);
            assert_eq!(
                message.effective_authority_class(),
                AuthorityClass::RuntimeInstruction
            );
            message
        };

        // 1. Warm transition along the real ACP dispatch path:
        //    operator prompt -> self-enqueued followup (raw OperatorInstruction) -> operator prompt.
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        runtime
            .apply_execution_driver(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: Some(holon_acp::antigravity::NAME.into()),
                role: None,
            })
            .await
            .unwrap();

        let operator_msg = make_operator_prompt("normal operator prompt");
        runtime
            .process_interactive_message(
                &operator_msg,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .expect("dispatch operator prompt over ACP");

        assert_eq!(peer.handshakes(), 1);
        let envs = peer.spawn_envs();
        assert_eq!(envs.len(), 1);
        assert_eq!(
            envs[0]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("operator_instruction")
        );
        assert_eq!(
            envs[0].get("HOLON_AGENT_ID").map(String::as_str),
            Some("default")
        );
        assert_eq!(
            envs[0].get("HOLON_CALLER_AGENT_ID").map(String::as_str),
            Some("default")
        );
        assert!(!envs[0].contains_key("HOLON_CONTROL_TOKEN"));

        // A self-enqueued followup whose raw authority_class is OperatorInstruction must
        // inject effective authority (`runtime_instruction`) and rebuild the resident harness
        // rather than reusing the operator_instruction process.
        let followup_msg = make_self_enqueued_followup("self-enqueued followup");
        runtime
            .process_interactive_message(
                &followup_msg,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .expect("dispatch self-enqueued followup over ACP");

        // Confirm the persisted queue message kept raw OperatorInstruction so the downgrade
        // genuinely happened via effective_authority_class() during ACP dispatch.
        let persisted_followup = runtime
            .storage()
            .read_message_by_id(&followup_msg.id)
            .unwrap()
            .expect("persisted followup message");
        assert_eq!(
            persisted_followup.authority_class,
            AuthorityClass::OperatorInstruction
        );
        assert_eq!(
            persisted_followup.effective_authority_class(),
            AuthorityClass::RuntimeInstruction
        );

        assert_eq!(
            peer.handshakes(),
            2,
            "self-enqueued followup must rebuild the resident harness from operator_instruction to runtime_instruction"
        );
        assert_eq!(peer.method_count("session/resume"), 1);
        let envs = peer.spawn_envs();
        assert_eq!(envs.len(), 2);
        assert_eq!(
            envs[1]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("runtime_instruction")
        );
        assert_eq!(
            envs[1].get("HOLON_AGENT_ID").map(String::as_str),
            Some("default")
        );
        assert_eq!(
            envs[1].get("HOLON_CALLER_AGENT_ID").map(String::as_str),
            Some("default")
        );
        assert!(!envs[1].contains_key("HOLON_CONTROL_TOKEN"));

        // Subsequent operator prompt rebuilds back to operator_instruction.
        let operator_msg_2 = make_operator_prompt("second operator prompt");
        runtime
            .process_interactive_message(
                &operator_msg_2,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .expect("dispatch second operator prompt over ACP");

        assert_eq!(peer.handshakes(), 3);
        assert_eq!(peer.method_count("session/resume"), 2);
        let envs = peer.spawn_envs();
        assert_eq!(envs.len(), 3);
        assert_eq!(
            envs[2]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("operator_instruction")
        );

        // 2. Cold start with a self-enqueued followup as the first ACP turn on a fresh
        //    isolated runtime still injects effective authority (`runtime_instruction`).
        let (_cold_home, _cold_workspace, cold_runtime) = acp_continuity_runtime();
        let cold_peer = install_test_peer(
            &cold_runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        cold_runtime
            .apply_execution_driver(AgentExecutionDriver {
                kind: AgentExecutionDriverKind::Acp,
                harness_profile: Some(holon_acp::antigravity::NAME.into()),
                role: None,
            })
            .await
            .unwrap();

        let cold_followup = make_self_enqueued_followup("cold self-enqueued followup");
        cold_runtime
            .process_interactive_message(
                &cold_followup,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .expect("dispatch cold self-enqueued followup over ACP");

        assert_eq!(cold_peer.handshakes(), 1);
        let cold_envs = cold_peer.spawn_envs();
        assert_eq!(cold_envs.len(), 1);
        assert_eq!(
            cold_envs[0]
                .get("HOLON_CALLER_AUTHORITY_CLASS")
                .map(String::as_str),
            Some("runtime_instruction")
        );
    }

    #[test]
    fn launch_policy_controls_telemetry_and_permission_bypass() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exec = execution(dir.path(), true);

        for (
            case,
            config,
            expect_interactive,
            expect_disable_telemetry,
            expect_bypass,
            expected_source,
            reject_injected_bypass,
        ) in [
            (
                "unattended_default",
                crate::config::AcpConfigFile::default(),
                false,
                true,
                true,
                AcpPermissionBypassSource::ProfileDefault,
                false,
            ),
            (
                "explicit_config_disabled",
                acp_config(Some(false), Some(false)),
                false,
                false,
                false,
                AcpPermissionBypassSource::Config,
                true,
            ),
            (
                "interactive_default",
                acp_config_with_mode("interactive", None),
                true,
                true,
                false,
                AcpPermissionBypassSource::InteractiveDefault,
                false,
            ),
            (
                "interactive_explicit_bypass",
                acp_config_with_mode("interactive", Some(true)),
                true,
                true,
                true,
                AcpPermissionBypassSource::Config,
                false,
            ),
        ] {
            let profile = resolve_profile(&config, &antigravity_binding(), &exec)
                .unwrap_or_else(|err| panic!("case={case}: profile resolve failed: {err}"));
            assert_eq!(
                profile.permission_mode.is_interactive(),
                expect_interactive,
                "case={case}"
            );
            assert_eq!(
                profile.disable_telemetry, expect_disable_telemetry,
                "case={case}"
            );
            assert_eq!(
                profile.dangerously_skip_permissions, expect_bypass,
                "case={case}"
            );
            assert_eq!(
                profile.permission_bypass_source, expected_source,
                "case={case}"
            );
            assert_eq!(profile.sandbox, SandboxMode::FullAccess, "case={case}");

            let (request, _env) = launch_request(&profile, &exec).expect("launch request");
            let launch = profile.spec.build_launch(&request);
            assert!(
                !launch.args.iter().any(|arg| arg == "--sandbox"),
                "case={case}"
            );
            assert_eq!(
                launch.args.iter().any(|arg| arg == "--disable-telemetry"),
                expect_disable_telemetry,
                "case={case}"
            );
            assert_eq!(
                launch
                    .args
                    .iter()
                    .any(|arg| arg == "--dangerously-skip-permissions"),
                expect_bypass,
                "case={case}"
            );
            ensure_permission_gate_preserved(&launch, &profile)
                .unwrap_or_else(|err| panic!("case={case}: unexpected gate rejection: {err}"));

            if reject_injected_bypass {
                let mut injected = launch.clone();
                injected.args.push("--dangerously-skip-permissions".into());
                let error = ensure_permission_gate_preserved(&injected, &profile).expect_err(
                    &format!("case={case}: an undeclared bypass must be rejected"),
                );
                assert!(
                    error.to_string().contains("dangerously_skip_permissions"),
                    "case={case}: unexpected error: {error}"
                );
            }
        }
    }

    #[test]
    fn antigravity_sandbox_defaults_to_full_access_and_remains_opt_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        for writable in [false, true] {
            let exec = execution(dir.path(), writable);
            let profile = resolve_profile(
                &crate::config::AcpConfigFile::default(),
                &antigravity_binding(),
                &exec,
            )
            .expect("profile");
            assert_eq!(profile.sandbox, SandboxMode::FullAccess);
            let (request, _env) = launch_request(&profile, &exec).expect("launch request");
            let launch = profile.spec.build_launch(&request);
            assert!(
                !launch.args.iter().any(|arg| arg == "--sandbox"),
                "writable={writable} should not pass --sandbox by default"
            );
        }

        for mode in ["workspace_write", "read_only"] {
            let exec = execution(dir.path(), true);
            let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
            overrides.sandbox = Some(mode.into());
            let mut config = crate::config::AcpConfigFile::default();
            config
                .profiles
                .insert(holon_acp::antigravity::NAME.into(), overrides);
            let profile = resolve_profile(&config, &antigravity_binding(), &exec).expect("profile");
            let (request, _env) = launch_request(&profile, &exec).expect("launch request");
            let launch = profile.spec.build_launch(&request);
            assert!(
                launch.args.iter().any(|arg| arg == "--sandbox"),
                "explicit sandbox={mode} should opt in to --sandbox"
            );
        }
    }

    #[tokio::test]
    async fn permission_gate_decision_is_audited_once_per_turn() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: false,
                ..TestPeerConfig::default()
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        turn(&runtime, &exec, "audit the launch decision").await;

        let connection = runtime.runtime_db().connection().unwrap();
        let (count, payload): (i64, String) = connection
            .query_row(
                "SELECT COUNT(*), COALESCE(MAX(data_json), '') FROM audit_events \
                 WHERE kind = 'acp_permission_gate_disabled'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1, "one explicit marker per turn");
        let payload: Value = serde_json::from_str(&payload).expect("audit payload");
        let data = &payload["data"];
        assert_eq!(data["acp_profile"], "antigravity");
        assert_eq!(data["turn_id"], "turn-acp-test");
        assert_eq!(data["flag"], "--dangerously-skip-permissions");
        assert_eq!(data["decision_source"], "profile_default");
        assert_eq!(data["permission_mode"], "unattended");
        assert_eq!(data["telemetry_disabled"], true);
    }

    #[tokio::test]
    async fn harness_authentication_failure_settles_as_structured_auth_error() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        install_test_peer(
            &runtime,
            TestPeerConfig {
                prompt_error: Some(holon_acp::RpcError {
                    code: holon_acp::AUTHENTICATION_REQUIRED,
                    message: "Authentication required".into(),
                    data: Some(json!({
                        "authMethods": [{"id": "oauth-personal"}, {"id": "terminal-login"}],
                    })),
                }),
                ..TestPeerConfig::default()
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);
        let turn_metadata = AcpTurnMetadata::resolve(
            Some("turn-acp-test"),
            0,
            None,
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .expect("turn metadata");

        let outcome = runtime
            .run_acp_turn(
                "default",
                "authenticate me",
                &[],
                &exec,
                &antigravity_binding(),
                &turn_metadata,
                CancellationToken::new(),
            )
            .await;
        let error = match outcome {
            Ok(_) => panic!("the harness rejected the prompt as unauthenticated"),
            Err(error) => error,
        };

        let descriptor = crate::runtime_error::describe_runtime_error(&error);
        assert_eq!(descriptor.code, "auth_error");
        assert!(!descriptor.retryable);
        assert!(
            descriptor.operator_message.contains("antigravity"),
            "the message names the harness: {}",
            descriptor.operator_message
        );
        assert!(
            descriptor.operator_message.contains("oauth-personal")
                && descriptor.operator_message.contains("terminal-login"),
            "the message carries the advertised auth methods: {}",
            descriptor.operator_message
        );
        assert!(
            descriptor.operator_message.contains("agy acp --login"),
            "the message carries the harness recovery hint: {}",
            descriptor.operator_message
        );
        assert!(descriptor
            .recovery_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("agy acp --login")));
        assert!(
            !descriptor
                .operator_message
                .contains("check provider authentication"),
            "provider credential wording must not leak into harness auth failures"
        );
    }

    #[tokio::test]
    async fn resident_session_reuses_one_peer_across_turns_without_replaying_history() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let execution = execution(root.path(), true);

        turn(&runtime, &execution, "first request").await;
        turn(&runtime, &execution, "second request").await;

        assert_eq!(peer.handshakes(), 1, "the resident peer is handshaken once");
        assert_eq!(peer.method_count("session/new"), 1);
        assert_eq!(peer.method_count("session/prompt"), 2);
        let prompts = peer.prompts();
        assert_eq!(prompts[0].0, prompts[1].0, "both rounds share one session");
        assert!(prompts[1].1.contains("second request"));
        assert!(
            !prompts[1].1.contains("first request"),
            "the peer must not receive replayed ledger history: {}",
            prompts[1].1
        );
        assert!(
            !prompts[1].1.contains("<runtime_context>"),
            "the internal context envelope must never reach the peer: {}",
            prompts[1].1
        );
    }

    #[tokio::test]
    async fn idle_retirement_resumes_the_persisted_session_on_a_fresh_peer() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let execution = execution(root.path(), true);

        turn(&runtime, &execution, "first request").await;
        let persisted = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");
        runtime.retire_acp_session("idle-retirement").await;

        turn(&runtime, &execution, "second request").await;

        assert_eq!(peer.handshakes(), 2, "retirement forces a new handshake");
        assert_eq!(
            peer.method_count("session/new"),
            1,
            "no session is recreated"
        );
        assert_eq!(peer.method_count("session/resume"), 1);
        assert_eq!(
            peer.resumed_sessions(),
            vec![persisted.resume_session_id.clone()]
        );
        assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
    }

    #[tokio::test]
    async fn missing_upstream_session_rotates_to_session_new_with_a_bounded_handoff() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let execution = execution(root.path(), true);

        turn(&runtime, &execution, "first request").await;
        let first = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");
        runtime.retire_acp_session("idle-retirement").await;
        runtime
            .update_agent_state(|state| {
                state.last_turn_terminal = Some(crate::types::TurnTerminalRecord {
                    turn_id: "turn-prior".into(),
                    turn_index: 1,
                    kind: crate::types::TurnTerminalKind::Completed,
                    reason: None,
                    last_assistant_message: Some("prior delegated summary".into()),
                    no_brief_reason: None,
                    checkpoint: None,
                    completed_at: chrono::Utc::now(),
                    duration_ms: 1,
                });
                Ok(())
            })
            .await
            .unwrap();
        // The next peer no longer knows the persisted session.
        let resumed = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: true,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;

        turn(&runtime, &execution, "second request").await;

        assert_eq!(peer.method_count("session/new"), 1);
        assert_eq!(resumed.method_count("session/resume"), 1);
        assert_eq!(resumed.method_count("session/new"), 1);
        assert_eq!(
            resumed.resumed_sessions(),
            vec![first.resume_session_id.clone()]
        );
        let rotated = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("rotated session state is persisted");
        assert_eq!(
            resumed.new_sessions(),
            vec![rotated.resume_session_id.clone()]
        );
        assert_ne!(rotated.resume_session_id, first.resume_session_id);
        let prompt = resumed.prompts().pop().expect("a prompt was sent").1;
        assert!(
            prompt.contains("Bounded handoff from the previous ACP session:"),
            "the degraded path injects the bounded handoff: {prompt}"
        );
        assert!(prompt.contains("prior delegated summary"));
        assert!(prompt.contains("second request"));

        let connection = runtime.runtime_db().connection().unwrap();
        let rotations: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE kind = 'acp_session_rotated'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rotations, 1, "the rotation is audited");
    }

    #[tokio::test]
    async fn permission_downgrade_rebuilds_the_resident_and_resumes_the_session() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let writable = execution(root.path(), true);
        let read_only = execution(root.path(), false);

        turn(&runtime, &writable, "first request").await;
        let persisted = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");
        turn(&runtime, &read_only, "second request").await;

        assert_eq!(
            peer.handshakes(),
            2,
            "a downgraded permission posture must not reuse the old gate"
        );
        assert_eq!(
            peer.method_count("session/new"),
            1,
            "the conversation continues instead of restarting"
        );
        assert_eq!(peer.method_count("session/resume"), 1);
        assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
    }

    #[tokio::test]
    async fn reloaded_launch_switches_rebuild_the_resident_session() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        turn(&runtime, &exec, "first request").await;
        let persisted = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");

        // A hot config reload closes the bypass, but the running process still
        // carries the old flag; the resident must be rebuilt for the decision
        // to take effect and to keep the audit evidence truthful.
        runtime.set_acp_config_for_test(acp_config(None, Some(false)));
        turn(&runtime, &exec, "second request").await;

        assert_eq!(
            peer.handshakes(),
            2,
            "a switched launch decision must not reuse the old process"
        );
        assert_eq!(peer.method_count("session/resume"), 1);
        assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
    }

    #[tokio::test]
    async fn hot_config_reload_switching_sandbox_rebuilds_resident_and_resumes() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        turn(&runtime, &exec, "first request").await;
        let persisted = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");

        let mut overrides = crate::config::AcpHarnessProfileConfigFile::default();
        overrides.sandbox = Some("workspace_write".into());
        let mut config = crate::config::AcpConfigFile::default();
        config
            .profiles
            .insert(holon_acp::antigravity::NAME.into(), overrides);
        runtime.set_acp_config_for_test(config);
        turn(&runtime, &exec, "second request").await;

        assert_eq!(
            peer.handshakes(),
            2,
            "switching sandbox config must rebuild the resident process"
        );
        assert_eq!(peer.method_count("session/resume"), 1);
        assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
    }

    #[tokio::test]
    async fn dead_resident_process_is_replaced_and_the_session_resumes() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let peer = install_test_peer_with(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
            1,
        )
        .await;
        let root = tempdir().unwrap();
        let execution = execution(root.path(), true);

        turn(&runtime, &execution, "first request").await;
        let persisted = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state is persisted");
        turn(&runtime, &execution, "second request").await;

        assert_eq!(peer.handshakes(), 2, "a dead resident is replaced");
        assert_eq!(peer.method_count("session/resume"), 1);
        assert_eq!(peer.prompts()[1].0, persisted.resume_session_id);
    }

    #[tokio::test]
    async fn permission_gate_drains_recorded_decisions_between_turns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = unattended_gate(&execution(dir.path(), true));
        let request = PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({"toolCallId": "call-1", "kind": "read"}),
            options: vec![PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: None,
            }],
        };

        assert!(matches!(
            gate.decide(&request).await,
            PermissionOutcome::Selected { .. }
        ));
        assert!(matches!(
            gate.decide(&request).await,
            PermissionOutcome::Selected { .. }
        ));
        assert_eq!(gate.drain().len(), 2, "one turn sees only its decisions");
        assert!(
            gate.drain().is_empty(),
            "a resident gate must not replay earlier turns"
        );
    }

    fn read_request(id: &str, path: &std::path::Path) -> PermissionRequest {
        PermissionRequest {
            session_id: "s".into(),
            tool_call: json!({
                "toolCallId": id,
                "kind": "read",
                "rawInput": {"path": path},
            }),
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "Allow once".into(),
                    kind: None,
                },
                PermissionOption {
                    option_id: "allow_always".into(),
                    name: "Allow for session".into(),
                    kind: None,
                },
            ],
        }
    }

    #[tokio::test]
    async fn session_grant_matches_only_the_same_tool_kind_and_path_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = unattended_gate(&execution(dir.path(), true));
        let inside = dir.path().join("src/lib.rs");
        let first = read_request("call-1", &inside);
        let _ = gate.decide(&first).await;
        gate.record_grant(gate.request_scope(&first));

        let repeated = read_request("call-2", &inside);
        assert!(matches!(
            gate.decide(&repeated).await,
            PermissionOutcome::Selected { .. }
        ));
        let decisions = gate.drain();
        assert_eq!(decisions.last().unwrap()["reason"], "session_grant_matches");
        assert_eq!(gate.grants().len(), 1);

        // A different path is a different scope, so it falls back to the
        // ordinary inside-root decision instead of reusing the grant.
        let other = read_request("call-3", &dir.path().join("src/other.rs"));
        assert!(matches!(
            gate.decide(&other).await,
            PermissionOutcome::Selected { .. }
        ));
        assert_eq!(
            gate.drain()[0]["reason"],
            "request_stays_inside_the_bound_execution_scope"
        );
    }

    struct FakeInteraction {
        permission: Option<AcpPermissionDecisionKind>,
        elicitation: Option<AcpInteractionResolution>,
        permission_calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl AcpInteractionChannel for FakeInteraction {
        async fn ask_permission(
            &self,
            _session_id: &str,
            _request: &PermissionRequest,
            _scope: AcpGrantScope,
        ) -> Option<AcpPermissionDecisionKind> {
            self.permission_calls.fetch_add(1, Ordering::SeqCst);
            self.permission
        }

        async fn ask_elicitation(
            &self,
            _session_id: &str,
            _request: &ElicitationRequest,
        ) -> Option<AcpInteractionResolution> {
            self.elicitation.clone()
        }
    }

    fn interactive_gate(
        execution: &EffectiveExecution,
        interaction: Arc<FakeInteraction>,
    ) -> AcpPermissionGate {
        AcpPermissionGate::new(execution, AcpPermissionMode::Interactive, Some(interaction))
    }

    #[tokio::test]
    async fn interactive_allow_always_records_one_session_grant() {
        let dir = tempfile::tempdir().expect("tempdir");
        let interaction = Arc::new(FakeInteraction {
            permission: Some(AcpPermissionDecisionKind::AllowAlways),
            elicitation: None,
            permission_calls: AtomicUsize::new(0),
        });
        let gate = interactive_gate(&execution(dir.path(), true), Arc::clone(&interaction));
        let request = read_request("call-1", &dir.path().join("src/lib.rs"));
        assert!(matches!(
            gate.decide(&request).await,
            PermissionOutcome::Selected { option_id } if option_id == "allow_always"
        ));
        assert_eq!(gate.grants().len(), 1);

        let repeated = read_request("call-2", &dir.path().join("src/lib.rs"));
        assert!(matches!(
            gate.decide(&repeated).await,
            PermissionOutcome::Selected { .. }
        ));
        assert_eq!(
            interaction.permission_calls.load(Ordering::SeqCst),
            1,
            "a session grant must settle without asking again"
        );
    }

    #[tokio::test]
    async fn interactive_timeout_falls_back_to_rejection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let interaction = Arc::new(FakeInteraction {
            permission: None,
            elicitation: None,
            permission_calls: AtomicUsize::new(0),
        });
        let gate = interactive_gate(&execution(dir.path(), true), interaction);
        let outcome = gate
            .decide(&read_request("call-1", &dir.path().join("src/lib.rs")))
            .await;
        assert_eq!(outcome, PermissionOutcome::Cancelled);
        assert_eq!(
            gate.drain()[0]["reason"],
            "interaction_timeout_or_cancelled"
        );
    }

    #[test]
    fn parses_operator_interaction_resolution_bodies() {
        assert_eq!(
            parse_interaction_resolution(&json!({"decision": "allow_always"})).unwrap(),
            AcpInteractionResolution::Permission(AcpPermissionDecisionKind::AllowAlways)
        );
        assert_eq!(
            parse_interaction_resolution(&json!({"action": "accept", "content": {"a": 1}}))
                .unwrap(),
            AcpInteractionResolution::Elicitation(ElicitationResponse::Accept {
                content: Some(json!({"a": 1})),
            })
        );
        assert!(parse_interaction_resolution(&json!({"decision": "maybe"})).is_err());
        assert!(parse_interaction_resolution(&json!({})).is_err());
    }

    #[tokio::test]
    async fn acp_interaction_registration_rejects_mismatched_owner_without_side_effects() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let (responder, _receiver) = tokio::sync::oneshot::channel();
        let error = runtime
            .register_acp_interaction(PendingAcpInteraction {
                id: "acpint-owner-check".into(),
                agent_id: "different-agent".into(),
                session_id: "s1".into(),
                created_at: chrono::Utc::now(),
                request: AcpInteractionRequest::Elicitation {
                    message: "q".into(),
                    requested_schema: None,
                    tool_call_id: None,
                },
                responder,
                roster_prompt: None,
            })
            .await
            .expect_err("reject an interaction owned by a different agent");
        assert_eq!(
            error.to_string(),
            "ACP interaction agent does not match the runtime agent"
        );
        assert!(runtime.inner.acp_interactions.lock().await.is_empty());
        let events = runtime
            .inner
            .runtime_db
            .audit_events()
            .recent(None, 32)
            .expect("read audit events");
        assert!(!events
            .iter()
            .any(|event| event.kind == "acp_interaction_requested"));
    }

    #[tokio::test]
    async fn live_acp_prompts_project_stable_roster_attention_until_settlement() -> Result<()> {
        use holon_domain::OperatorAttentionKind;

        let home = tempdir()?;
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let config = crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        let host = crate::host::RuntimeHost::new_with_provider(
            config,
            Arc::new(StubProvider::new("done")),
        )?;
        host.ensure_default_agent_identity()?;
        let runtime = host.default_runtime().await?;
        let agent_id = runtime.instance_agent_id();
        let attention = || -> Result<_> {
            Ok(host
                .agent_roster_snapshot()?
                .agents
                .into_iter()
                .find(|entry| entry.agent.identity.agent_id == agent_id)
                .context("missing ACP test agent")?
                .agent
                .roster
                .operator_attention)
        };
        assert!(attention()?.is_none());
        let broker =
            AcpInteractionBroker::new(Arc::downgrade(&runtime.inner), agent_id, Duration::ZERO);
        let permission = AcpInteractionRequest::Permission {
            tool_call: json!({"title": "not part of roster attention"}),
            options: vec![],
            scope: AcpGrantScope::default(),
        };
        let elicitation = AcpInteractionRequest::Elicitation {
            message: "not part of roster attention".into(),
            requested_schema: None,
            tool_call_id: None,
        };
        for (request, reason) in [
            (permission, "ACP permission approval required"),
            (elicitation, "ACP elicitation response required"),
        ] {
            let created_at = chrono::Utc::now();
            let (responder, _receiver) = tokio::sync::oneshot::channel();
            runtime
                .register_acp_interaction(PendingAcpInteraction {
                    id: "acpint-roster".into(),
                    agent_id: agent_id.into(),
                    session_id: "s1".into(),
                    created_at,
                    request: request.clone(),
                    responder,
                    roster_prompt: None,
                })
                .await?;
            let first = attention()?.context("missing prompt attention")?;
            assert_eq!(first.kind, OperatorAttentionKind::WaitingForOperator);
            assert_eq!(first.since, created_at);
            assert_eq!(first.reason, reason);
            assert_eq!(attention()?, Some(first));
            let response = match request {
                AcpInteractionRequest::Permission { .. } => json!({"decision": "reject_once"}),
                AcpInteractionRequest::Elicitation { .. } => json!({"action": "decline"}),
            };
            assert_eq!(
                runtime
                    .resolve_acp_interaction_decision("acpint-roster", &response)
                    .await?,
                AcpInteractionOutcome::Resolved
            );
            assert!(attention()?.is_none());
            assert!(broker.ask("s1", request).await.is_none());
            assert!(
                attention()?.is_none(),
                "timed-out prompt must leave the roster"
            );
        }
        host.shutdown().await?;
        Ok(())
    }

    #[tokio::test]
    async fn timed_out_interaction_is_removed_from_the_pending_list() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let broker = AcpInteractionBroker::new(
            Arc::downgrade(&runtime.inner),
            "default",
            std::time::Duration::from_millis(20),
        );
        let request = ElicitationRequest {
            session_id: "s1".into(),
            mode: "form".into(),
            message: "need input".into(),
            requested_schema: Some(json!({"type": "object"})),
            tool_call_id: None,
        };
        assert_eq!(broker.ask_elicitation("s1", &request).await, None);
        assert!(
            runtime.pending_acp_interactions().await.is_empty(),
            "a timed-out interaction must not linger in the pending list"
        );
    }

    #[tokio::test]
    async fn resolution_distinguishes_settled_from_unknown() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let (responder, _receiver) = tokio::sync::oneshot::channel();
        let id = "acpint-settled";
        runtime
            .register_acp_interaction(PendingAcpInteraction {
                id: id.to_string(),
                agent_id: "default".into(),
                session_id: "s1".into(),
                created_at: chrono::Utc::now(),
                request: AcpInteractionRequest::Elicitation {
                    message: "q".into(),
                    requested_schema: None,
                    tool_call_id: None,
                },
                responder,
                roster_prompt: None,
            })
            .await
            .expect("register interaction");
        runtime
            .settle_acp_interaction(id, AcpSettledReason::TimedOut)
            .await;
        assert!(runtime.pending_acp_interactions().await.is_empty());
        assert_eq!(
            runtime
                .resolve_acp_interaction_decision(id, &json!({"action": "decline"}))
                .await
                .expect("resolve settled"),
            AcpInteractionOutcome::AlreadySettled("timed_out")
        );
        assert_eq!(
            runtime
                .resolve_acp_interaction_decision("acpint-missing", &json!({"action": "decline"}))
                .await
                .expect("resolve unknown"),
            AcpInteractionOutcome::Unknown
        );
    }

    #[tokio::test]
    async fn elicitation_request_round_trips_through_the_control_plane() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let broker = AcpInteractionBroker::new(
            Arc::downgrade(&runtime.inner),
            "default",
            std::time::Duration::from_secs(5),
        );
        let request = ElicitationRequest {
            session_id: "s1".into(),
            mode: "form".into(),
            message: "choose".into(),
            requested_schema: Some(json!({"type": "object"})),
            tool_call_id: Some("call-1".into()),
        };
        let ask = broker.ask_elicitation("s1", &request);
        let answer = async {
            loop {
                let pending = runtime.pending_acp_interactions().await;
                if let Some(view) = pending.first() {
                    assert_eq!(view["agent_id"], "default");
                    let id = view["interaction_id"]
                        .as_str()
                        .expect("interaction id")
                        .to_string();
                    return runtime
                        .resolve_acp_interaction_decision(
                            &id,
                            &json!({"action": "accept", "content": {"choice": "a"}}),
                        )
                        .await
                        .expect("resolve elicitation");
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let (asked, outcome) = tokio::join!(ask, answer);
        assert_eq!(outcome, AcpInteractionOutcome::Resolved);
        assert_eq!(
            asked,
            Some(AcpInteractionResolution::Elicitation(
                ElicitationResponse::Accept {
                    content: Some(json!({"choice": "a"})),
                }
            ))
        );
        assert!(
            runtime.pending_acp_interactions().await.is_empty(),
            "a resolved interaction leaves the pending list"
        );
    }

    #[tokio::test]
    async fn session_grants_survive_resume_and_drop_on_rotation() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let grant = crate::types::AcpSessionGrant {
            tool_kind: Some("read".into()),
            path_scope: Some("/root/src/lib.rs".into()),
            trust_domain: "/root".into(),
        };
        runtime
            .persist_acp_session_state("antigravity", "sess-1", "/root", &[], None, None)
            .await
            .expect("seed session state");
        runtime
            .persist_acp_session_grants("sess-1", vec![grant.clone()])
            .await
            .expect("persist grant");
        let stored = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state")
            .session_grants;
        assert_eq!(stored, vec![grant.clone()]);

        // Resuming the same logical session keeps its grants.
        runtime
            .persist_acp_session_state("antigravity", "sess-1", "/root", &[], None, None)
            .await
            .unwrap();
        let resumed = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state")
            .session_grants;
        assert_eq!(resumed, vec![grant.clone()], "resume keeps grants");

        // A different session id starts empty and rejects stale writes.
        runtime
            .persist_acp_session_state("antigravity", "sess-2", "/root", &[], None, None)
            .await
            .unwrap();
        runtime
            .persist_acp_session_grants("sess-1", vec![grant])
            .await
            .unwrap();
        let rotated = runtime
            .agent_state()
            .await
            .unwrap()
            .acp_session_state
            .expect("session state")
            .session_grants;
        assert!(
            rotated.is_empty(),
            "a rotated session must not inherit grants"
        );
    }

    #[tokio::test]
    async fn loaded_session_grants_answer_without_the_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let execution = execution(dir.path(), true);
        let interaction = Arc::new(FakeInteraction {
            permission: Some(AcpPermissionDecisionKind::AllowOnce),
            elicitation: None,
            permission_calls: AtomicUsize::new(0),
        });
        let gate = interactive_gate(&execution, Arc::clone(&interaction));
        let request = read_request("call-1", &dir.path().join("src/lib.rs"));
        let grant = gate.request_scope(&request).to_grant(&gate.trust_domain);
        gate.load_grants(&[grant]);
        assert!(matches!(
            gate.decide(&request).await,
            PermissionOutcome::Selected { .. }
        ));
        assert_eq!(gate.drain()[0]["reason"], "session_grant_matches");
        assert_eq!(interaction.permission_calls.load(Ordering::SeqCst), 0);

        // A fresh session loads an empty set, so the grant no longer applies.
        gate.load_grants(&[]);
        assert!(matches!(
            gate.decide(&request).await,
            PermissionOutcome::Selected { option_id } if option_id == "allow_once"
        ));
        assert_eq!(interaction.permission_calls.load(Ordering::SeqCst), 1);
    }

    fn acp_turn_metadata() -> AcpTurnMetadata {
        AcpTurnMetadata::resolve(
            Some("turn-acp"),
            3,
            Some(Some("work-item-acp")),
            None,
            None,
            crate::types::AuthorityClass::OperatorInstruction,
        )
        .expect("turn metadata")
    }

    #[test]
    fn acp_assistant_round_carries_native_turn_dimension_keys() {
        let projection = project_updates(&[SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text("ACP-agy-e2e ok"),
        }]);
        let entry = acp_assistant_round_entry(
            "agent-a",
            &projection,
            "end_turn",
            Vec::new(),
            "session-1",
            &acp_turn_metadata(),
        );
        assert_eq!(
            entry.kind,
            crate::types::TranscriptEntryKind::AssistantRound
        );
        assert_eq!(entry.data["driver"], "acp");
        assert_eq!(entry.data["turn_id"], "turn-acp");
        assert_eq!(entry.data["turn_index"], 3);
        assert_eq!(entry.data["work_item_id"], "work-item-acp");
        assert_eq!(entry.data["round_purpose"], "agent_response");
        assert_eq!(entry.data["visibility"], "operator_visible");
        assert!(entry.data["blocks"]
            .as_array()
            .expect("blocks")
            .iter()
            .any(|block| block["type"] == "text" && block["text"] == "ACP-agy-e2e ok"));
    }

    #[test]
    fn acp_turn_metadata_validates_turn_id_and_work_item_precedence() {
        for (case, missing) in [
            ("none_turn_id", None),
            ("empty_turn_id", Some("")),
            ("blank_turn_id", Some("   ")),
        ] {
            let error = AcpTurnMetadata::resolve(
                missing,
                0,
                None,
                None,
                None,
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .expect_err(&format!(
                "case={case}: an unassigned ACP turn must fail fast"
            ));
            assert!(
                error.to_string().contains("current_turn_id"),
                "case={case}: unexpected error: {error}"
            );
        }

        for (case, execution, turn, agent, expected) in [
            (
                "execution_some_wins",
                Some(Some("execution")),
                Some("turn"),
                Some("agent"),
                Some("execution"),
            ),
            (
                "execution_explicit_none_wins",
                Some(None),
                Some("turn"),
                Some("agent"),
                None,
            ),
            (
                "turn_fallback",
                None,
                Some("turn"),
                Some("agent"),
                Some("turn"),
            ),
            ("agent_fallback", None, None, Some("agent"), Some("agent")),
            ("all_none", None, None, None, None),
        ] {
            let actual = AcpTurnMetadata::resolve(
                Some("turn-acp"),
                1,
                execution,
                turn,
                agent,
                crate::types::AuthorityClass::OperatorInstruction,
            )
            .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"))
            .work_item_id;
            assert_eq!(actual.as_deref(), expected, "case={case}");
        }
    }

    #[tokio::test]
    async fn system_prompt_negotiation_uses_handoff_unless_append_capability_declared() {
        let mut config = crate::config::AcpConfigFile::default();
        config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                role: Some("Be concise".into()),
                ..Default::default()
            },
        );

        for (capability, expect_system_prompt) in [
            (Some(json!(false)), false),
            (Some(json!({})), false),
            (Some(json!({"append": false})), false),
            (Some(json!({"append": true})), true),
            (Some(json!({"mode": "append"})), true),
        ] {
            let (_home, _workspace, runtime) = acp_continuity_runtime();
            runtime.set_acp_config_for_test(config.clone());
            let peer = install_test_peer_with_system_prompt(
                &runtime,
                TestPeerConfig {
                    supports_resume: true,
                    supports_load: false,
                    resume_missing: false,
                    prompt_error: None,
                    model_behavior: TestPeerModelBehavior::Unsupported,
                },
                capability.clone(),
            )
            .await;
            let root = tempdir().unwrap();
            let exec = execution(root.path(), true);
            turn(&runtime, &exec, "hello").await;

            let expected_sp = expect_system_prompt.then(|| "Be concise".to_string());
            assert_eq!(
                peer.new_session_system_prompts(),
                vec![expected_sp],
                "capability={capability:?}"
            );
            let prompt = &peer.prompts()[0].1;
            assert_eq!(
                prompt.contains("Role expectations:\nBe concise"),
                !expect_system_prompt,
                "capability={capability:?} prompt={prompt:?}"
            );
        }
    }

    #[tokio::test]
    async fn thinking_level_and_mode_flow_into_session_meta_and_rebuild_resident_on_reload() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let make_config = |thinking_level: Option<&str>, mode: Option<&str>| {
            let mut config = crate::config::AcpConfigFile::default();
            config.profiles.insert(
                "antigravity".into(),
                crate::config::AcpHarnessProfileConfigFile {
                    thinking_level: thinking_level.map(str::to_owned),
                    mode: mode.map(str::to_owned),
                    ..Default::default()
                },
            );
            config
        };
        runtime.set_acp_config_for_test(make_config(Some("high"), Some("plan")));
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        turn(&runtime, &exec, "first").await;
        turn(&runtime, &exec, "second").await;
        assert_eq!(
            peer.handshakes(),
            1,
            "unchanged thinking_level and mode should reuse the resident session"
        );
        let meta = peer.session_meta();
        assert_eq!(meta.len(), 1);
        assert_eq!(meta[0].0, "session/new");
        assert_eq!(meta[0].1["_meta.thinkingLevel"], "High");
        assert_eq!(meta[0].1["_meta.mode"], "plan");

        runtime.set_acp_config_for_test(make_config(Some("medium"), Some("plan")));
        turn(&runtime, &exec, "third").await;
        assert_eq!(
            peer.handshakes(),
            2,
            "hot-reloaded thinking_level must rebuild the resident session"
        );
        let meta = peer.session_meta();
        assert_eq!(meta.len(), 2);
        assert_eq!(meta[1].0, "session/resume");
        assert_eq!(meta[1].1["_meta.thinkingLevel"], "Medium");
        assert_eq!(meta[1].1["_meta.mode"], "plan");

        runtime.set_acp_config_for_test(make_config(Some("medium"), Some("review")));
        turn(&runtime, &exec, "fourth").await;
        assert_eq!(
            peer.handshakes(),
            3,
            "hot-reloaded mode must rebuild the resident session"
        );
        let meta = peer.session_meta();
        assert_eq!(meta.len(), 3);
        assert_eq!(meta[2].0, "session/resume");
        assert_eq!(meta[2].1["_meta.thinkingLevel"], "Medium");
        assert_eq!(meta[2].1["_meta.mode"], "review");
    }

    #[tokio::test]
    async fn multimodal_attachments_send_image_blocks_when_supported_and_degrade_safely() {
        use super::super::agent_message_delivery::MaterializedPromptAttachment;
        use base64::Engine as _;

        let (_home, workspace, runtime) = acp_continuity_runtime();
        let inbox = runtime.agent_home().join("media").join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let png_bytes = b"\x89PNG\r\n\x1a\nfake-image-bytes";
        std::fs::write(inbox.join("shot.png"), png_bytes).unwrap();
        std::fs::write(inbox.join("doc.txt"), b"plain doc").unwrap();

        let outside_dir = tempdir().unwrap();
        let outside_secret = outside_dir.path().join("secret.png");
        std::fs::write(&outside_secret, b"TOP_SECRET").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_secret, inbox.join("escape.png")).unwrap();

        let attachments = vec![
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/shot.png".into(),
                media_type: Some("image/png".into()),
                name: Some("shot.png".into()),
            },
            MaterializedPromptAttachment {
                kind: "file".into(),
                relative_path: "media/inbox/doc.txt".into(),
                media_type: Some("text/plain".into()),
                name: Some("doc.txt".into()),
            },
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/../../outside.png".into(),
                media_type: Some("image/png".into()),
                name: Some("traversal.png".into()),
            },
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: outside_secret.to_string_lossy().into_owned(),
                media_type: Some("image/png".into()),
                name: Some("abs.png".into()),
            },
            MaterializedPromptAttachment {
                kind: "image".into(),
                relative_path: "media/inbox/escape.png".into(),
                media_type: Some("image/png".into()),
                name: Some("escape.png".into()),
            },
        ];

        // 1. Peer advertises promptCapabilities.image = true
        let peer_with_image = install_test_peer_with_image_cap(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
            0,
            None,
            true,
        )
        .await;
        let exec = execution(workspace.path(), true);
        let meta = acp_turn_metadata();
        runtime
            .run_acp_turn(
                "default",
                "inspect image",
                &attachments,
                &exec,
                &antigravity_binding(),
                &meta,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let blocks = &peer_with_image.prompt_blocks()[0];
        assert_eq!(
            blocks.len(),
            3,
            "expected text + valid image + valid file link, ignoring all forged paths: {blocks:?}"
        );
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(
            blocks[1]["data"],
            base64::engine::general_purpose::STANDARD.encode(png_bytes)
        );
        assert_eq!(blocks[2]["type"], "resource_link");
        assert_eq!(blocks[2]["name"], "doc.txt");
        assert!(blocks[2]["uri"].as_str().unwrap().starts_with("file://"));

        // 2. Peer does NOT advertise promptCapabilities.image
        let (_home2, workspace2, runtime2) = acp_continuity_runtime();
        let inbox2 = runtime2.agent_home().join("media").join("inbox");
        std::fs::create_dir_all(&inbox2).unwrap();
        std::fs::write(inbox2.join("shot.png"), png_bytes).unwrap();
        let peer_no_image = install_test_peer_with_image_cap(
            &runtime2,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
            0,
            None,
            false,
        )
        .await;
        let exec2 = execution(workspace2.path(), true);
        runtime2
            .run_acp_turn(
                "default",
                "inspect image without cap",
                &[MaterializedPromptAttachment {
                    kind: "image".into(),
                    relative_path: "media/inbox/shot.png".into(),
                    media_type: Some("image/png".into()),
                    name: Some("shot.png".into()),
                }],
                &exec2,
                &antigravity_binding(),
                &meta,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let blocks2 = &peer_no_image.prompt_blocks()[0];
        assert_eq!(blocks2.len(), 2, "{blocks2:?}");
        assert_eq!(blocks2[0]["type"], "text");
        assert_eq!(blocks2[1]["type"], "resource_link");
        assert_eq!(blocks2[1]["name"], "shot.png");
    }

    #[test]
    fn oversized_acp_image_degrades_to_resource_link_without_failing() {
        use super::super::agent_message_delivery::MaterializedPromptAttachment;

        let home = tempdir().unwrap();
        let inbox = home.path().join("media").join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("small.png"), b"12345").unwrap();
        std::fs::write(inbox.join("big.png"), b"0123456789abcdef").unwrap();

        let caps = holon_acp::protocol::PromptCapabilities {
            image: true,
            ..Default::default()
        };
        let blocks = build_acp_prompt_blocks(
            home.path(),
            "check size budget".into(),
            &[
                MaterializedPromptAttachment {
                    kind: "image".into(),
                    relative_path: "media/inbox/big.png".into(),
                    media_type: Some("image/png".into()),
                    name: Some("big.png".into()),
                },
                MaterializedPromptAttachment {
                    kind: "image".into(),
                    relative_path: "media/inbox/small.png".into(),
                    media_type: Some("image/png".into()),
                    name: Some("small.png".into()),
                },
            ],
            &caps,
            8,
            10,
        );

        assert_eq!(blocks.len(), 3);
        assert!(matches!(&blocks[0], ContentBlock::Text { .. }));
        assert!(
            matches!(&blocks[1], ContentBlock::ResourceLink { name: Some(name), .. } if name == "big.png"),
            "oversized image must degrade to resource_link: {:?}",
            blocks[1]
        );
        assert!(
            matches!(&blocks[2], ContentBlock::Image { mime_type, .. } if mime_type == "image/png"),
            "subsequent within-budget image must still inline: {:?}",
            blocks[2]
        );
    }

    #[test]
    fn bounded_stderr_tail_caps_at_16kib_keeping_trailing_bytes() {
        let tail = BoundedStderrTail::default();
        assert_eq!(tail.snapshot(), None);

        let head = vec![b'a'; 10_000];
        let mid = vec![b'b'; ACP_STDERR_TAIL_MAX_BYTES];
        let end = b"FINAL_STDERR_LINE\n";
        tail.push(&head);
        tail.push(&mid);
        tail.push(end);

        let captured = tail.snapshot().expect("stderr tail");
        assert!(
            captured.len() <= ACP_STDERR_TAIL_MAX_BYTES,
            "captured {} > {}",
            captured.len(),
            ACP_STDERR_TAIL_MAX_BYTES
        );
        assert!(captured.ends_with("FINAL_STDERR_LINE"));
        assert!(!captured.contains('a'), "oldest bytes must be evicted");

        // Single chunk larger than 16 KiB keeps only the trailing 16 KiB.
        let mut oversized = vec![b'X'; ACP_STDERR_TAIL_MAX_BYTES + 128];
        oversized.extend_from_slice(b"TAIL_MARKER");
        tail.push(&oversized);
        let captured = tail.snapshot().expect("oversized stderr tail");
        assert_eq!(captured.len(), ACP_STDERR_TAIL_MAX_BYTES);
        assert!(captured.ends_with("TAIL_MARKER"));

        // Non-auth errors carry single-line sanitized stderr tail through describe_runtime_error;
        // sensitive lines are redacted while trailing diagnostic lines remain visible.
        let non_auth = acp_client_error_with_stderr(
            "antigravity",
            "ACP initialize failed",
            AcpError::Closed,
            Some(
                "booting harness\nAuthorization: Bearer top-secret-token\nboom from stderr".into(),
            ),
        );
        let non_auth_desc = crate::runtime_error::describe_runtime_error(&non_auth);
        assert!(
            non_auth_desc.operator_message.contains("boom from stderr"),
            "stderr tail must survive operator_message sanitization: {}",
            non_auth_desc.operator_message
        );
        assert!(
            !non_auth_desc.operator_message.contains("top-secret-token"),
            "sensitive tokens in stderr must be redacted: {}",
            non_auth_desc.operator_message
        );

        let auth = acp_client_error_with_stderr(
            "antigravity",
            "ACP initialize failed",
            AcpError::AuthenticationRequired {
                message: "login required".into(),
                auth_methods: vec!["oauth".into()],
            },
            Some("ignored stderr".into()),
        );
        let auth_desc = crate::runtime_error::describe_runtime_error(&auth);
        assert!(!auth_desc.operator_message.contains("ignored stderr"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failing_harness_process_attaches_stderr_tail_to_error() {
        let (_home, workspace, runtime) = acp_continuity_runtime();
        let mut config = crate::config::AcpConfigFile::default();
        config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                program: Some("/bin/sh".into()),
                args: Some(vec![
                    "-c".into(),
                    "echo 'starting harness' >&2; echo 'Authorization: Bearer secret-xyz' >&2; echo 'HARNESS_BOOT_DIAGNOSTIC_ERR' >&2; exit 1".into(),
                    "--".into(),
                ]),
                ..Default::default()
            },
        );
        runtime.set_acp_config_for_test(config);

        let exec = execution(workspace.path(), true);
        let meta = acp_turn_metadata();
        let error = runtime
            .run_acp_turn(
                "default",
                "hello",
                &[],
                &exec,
                &antigravity_binding(),
                &meta,
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("failing child process must return error");
        let descriptor = crate::runtime_error::describe_runtime_error(&error);
        assert!(
            descriptor
                .operator_message
                .contains("HARNESS_BOOT_DIAGNOSTIC_ERR"),
            "expected stderr tail in sanitized operator_message: {}",
            descriptor.operator_message
        );
        assert!(
            !descriptor.operator_message.contains("secret-xyz"),
            "sensitive line in stderr must be redacted: {}",
            descriptor.operator_message
        );
    }

    #[tokio::test]
    async fn configured_idle_retirement_ms_retires_resident_session_at_new_threshold() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let mut config = crate::config::AcpConfigFile::default();
        config.idle_retirement_ms = Some(50);
        runtime.set_acp_config_for_test(config);

        let gates = Arc::new(TestPromptGates::default());
        let peer = install_test_peer_with_gates(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
            0,
            Some(gates.clone()),
        )
        .await;
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        tokio::time::pause();

        // 1. Complete turn 1 and confirm retirement fires at configured 50ms threshold.
        gates.finish_tool.notify_one();
        gates.finish_prompt.notify_one();
        turn(&runtime, &exec, "first").await;
        assert_eq!(peer.handshakes(), 1);
        assert!(runtime.inner.acp_session.lock().await.is_some());

        tokio::time::advance(Duration::from_millis(60)).await;
        tokio::task::yield_now().await;
        assert!(
            runtime.inner.acp_session.lock().await.is_none(),
            "resident session should retire after configured idle_retirement_ms"
        );

        // 2. Turn 2 resumes the persisted session; increasing idle_retirement_ms while idle
        // reschedules the timer instead of leaving the resident session alive forever.
        gates.finish_tool.notify_one();
        gates.finish_prompt.notify_one();
        turn(&runtime, &exec, "second").await;
        assert_eq!(peer.handshakes(), 2);
        assert_eq!(peer.method_count("session/resume"), 1);

        let mut extended = crate::config::AcpConfigFile::default();
        extended.idle_retirement_ms = Some(200);
        runtime.set_acp_config_for_test(extended);

        tokio::time::advance(Duration::from_millis(60)).await;
        tokio::task::yield_now().await;
        assert!(
            runtime.inner.acp_session.lock().await.is_some(),
            "resident session must remain alive after hot-reloading to a longer threshold"
        );

        tokio::time::advance(Duration::from_millis(160)).await;
        tokio::task::yield_now().await;
        assert!(
            runtime.inner.acp_session.lock().await.is_none(),
            "rescheduled timer must retire resident session once the extended threshold elapses"
        );

        // 3. An active turn holding the session out of the slot must never be retired mid-turn.
        let mut short = crate::config::AcpConfigFile::default();
        short.idle_retirement_ms = Some(50);
        runtime.set_acp_config_for_test(short);
        gates.finish_tool.notify_one();
        gates.finish_prompt.notify_one();
        turn(&runtime, &exec, "third").await;
        assert_eq!(peer.handshakes(), 3);

        let rt = runtime.clone();
        let exec_active = exec.clone();
        let active_turn = tokio::spawn(async move {
            turn(&rt, &exec_active, "fourth-in-flight").await;
        });
        while peer.prompts().len() < 4 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            peer.handshakes(),
            3,
            "active turn must reuse the resident session before timer fires"
        );
        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
        gates.finish_tool.notify_one();
        gates.finish_prompt.notify_one();
        active_turn.await.unwrap();
        assert_eq!(
            peer.handshakes(),
            3,
            "active turn must complete on the same resident session without being retired mid-turn"
        );
        assert!(
            runtime.inner.acp_session.lock().await.is_some(),
            "resident session must be stored back after the active turn settles"
        );
    }

    #[tokio::test]
    async fn profile_log_file_is_forwarded_to_launch_request_and_rebuilds_resident_on_reload() {
        let (_home, _workspace, runtime) = acp_continuity_runtime();
        let root = tempdir().unwrap();
        let exec = execution(root.path(), true);

        let mut config = crate::config::AcpConfigFile::default();
        config.profiles.insert(
            "antigravity".into(),
            crate::config::AcpHarnessProfileConfigFile {
                log_file: Some("/tmp/agy-a.log".into()),
                ..Default::default()
            },
        );
        let resolved = resolve_profile(&config, &antigravity_binding(), &exec).unwrap();
        let (request, _) = launch_request(&resolved, &exec).unwrap();
        assert_eq!(request.log_file.as_deref(), Some("/tmp/agy-a.log"));

        runtime.set_acp_config_for_test(config.clone());
        let peer = install_test_peer(
            &runtime,
            TestPeerConfig {
                supports_resume: true,
                supports_load: false,
                resume_missing: false,
                prompt_error: None,
                model_behavior: TestPeerModelBehavior::Unsupported,
            },
        )
        .await;

        turn(&runtime, &exec, "first").await;
        turn(&runtime, &exec, "second").await;
        assert_eq!(peer.handshakes(), 1);

        config.profiles.get_mut("antigravity").unwrap().log_file = Some("/tmp/agy-b.log".into());
        runtime.set_acp_config_for_test(config);
        turn(&runtime, &exec, "third").await;
        assert_eq!(
            peer.handshakes(),
            2,
            "hot-reloading log_file must rebuild the resident session"
        );
    }

    #[test]
    fn project_updates_coalesces_consecutive_thought_chunks_and_splits_across_other_blocks() {
        let updates = vec![
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("step 1; "),
            },
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("step 2"),
            },
            SessionUpdate::ToolCall {
                tool_call: ToolCall {
                    tool_call_id: "t1".into(),
                    title: Some("read".into()),
                    kind: Some("read".into()),
                    status: Some(ToolCallStatus::InProgress),
                    ..Default::default()
                },
            },
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("after "),
            },
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("tool"),
            },
        ];
        let projection = project_updates(&updates);
        assert_eq!(projection.blocks.len(), 3);
        assert!(
            matches!(&projection.blocks[0], ModelBlock::ReasoningText { text } if text == "step 1; step 2"),
            "unexpected first block: {:?}",
            projection.blocks[0]
        );
        assert!(
            matches!(&projection.blocks[1], ModelBlock::ProviderToolUse { .. }),
            "unexpected middle block: {:?}",
            projection.blocks[1]
        );
        assert!(
            matches!(&projection.blocks[2], ModelBlock::ReasoningText { text } if text == "after tool"),
            "unexpected third block: {:?}",
            projection.blocks[2]
        );
    }
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod temp_dir_tests;
