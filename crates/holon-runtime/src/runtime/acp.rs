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
use holon_acp::harness::{AcpHarnessSpec, HarnessPolicy, LaunchRequest, SandboxMode};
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
    let mut spec = registry.get(&binding.profile).cloned().ok_or_else(|| {
        anyhow!(
            "unknown ACP harness profile `{}`; available: {}",
            binding.profile,
            registry.names().collect::<Vec<_>>().join(", ")
        )
    })?;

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
        .filter(|_| spec.policy == HarnessPolicy::LegacyFlags)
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
        spec.policy,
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
            None => (
                spec.dangerously_skip_permissions_arg.is_some(),
                AcpPermissionBypassSource::ProfileDefault,
            ),
        };

    if spec.policy != HarnessPolicy::LegacyFlags {
        // The active workspace is also attached. Its canonical root can still
        // be a second root when execution is projected into a worktree.
        ensure!(
            execution
                .attached_workspaces
                .iter()
                .all(|(id, root)| is_active_workspace_entry(execution, id, root)),
            "ACP profile `{}` requires a single execution root; remove additional workspaces",
            spec.name
        );
        ensure!(
            !dangerously_skip_permissions && override_sandbox != Some(SandboxMode::FullAccess),
            "ACP profile `{}` does not support permission bypass or full_access",
            spec.name
        );
        ensure!(
            sandbox != SandboxMode::ReadOnly || spec.policy == HarnessPolicy::SandboxModeOption,
            "ACP profile `{}` cannot enforce read-only access; choose a compatible profile",
            spec.name
        );
        ensure!(
            log_file.is_none() && overrides.and_then(|p| p.disable_telemetry) != Some(true),
            "ACP profile `{}` does not support log_file or disable_telemetry flags",
            spec.name
        );
        ensure!(
            profile_env == spec.filter_env(&profile_env),
            "ACP profile `{}` contains an unsupported environment variable; check its allowlist",
            spec.name
        );
        let mode = required_permission_mode(spec.policy, sandbox);
        ensure!(
            session_options
                .mode
                .as_deref()
                .is_none_or(|value| Some(value) == mode),
            "ACP profile `{}` only supports mode `{}` for this workspace",
            spec.name,
            mode.unwrap_or("not available")
        );
    }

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
    policy: HarnessPolicy,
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
            if policy == HarnessPolicy::LegacyFlags || effective.allows_write() {
                SandboxMode::FullAccess
            } else {
                SandboxMode::ReadOnly
            }
        }
        None => {
            if policy == HarnessPolicy::LegacyFlags {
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

/// Whether an attached workspace entry is the active execution workspace itself.
///
/// Both workspace identity and execution root must match: a canonical root
/// still counts as a separate root when execution is projected into a worktree,
/// and a different workspace ID on the same path is not the active workspace.
fn is_active_workspace_entry(
    execution: &EffectiveExecution,
    id: &str,
    root: &std::path::Path,
) -> bool {
    execution.workspace.workspace_id() == Some(id) && root == execution.workspace.execution_root()
}

/// Extract additional workspace directories for the given harness policy.
///
/// Single-execution-root profiles exclude the active workspace self-entry so
/// launch arguments and `session/new` / `session/load` / `session/resume` do
/// not send `cwd` again as an additional directory. `LegacyFlags` preserves
/// existing behavior.
fn additional_directories_for_policy(
    execution: &EffectiveExecution,
    policy: HarnessPolicy,
) -> Vec<String> {
    execution
        .attached_workspaces
        .iter()
        .filter(|(id, root)| {
            policy == HarnessPolicy::LegacyFlags || !is_active_workspace_entry(execution, id, root)
        })
        .map(|(_, path)| path.to_string_lossy().into_owned())
        .collect()
}

/// Build the launch command and environment for one harness process.
fn launch_request(
    profile: &ResolvedProfile,
    execution: &EffectiveExecution,
) -> Result<(LaunchRequest, Vec<(String, String)>)> {
    let root = execution.workspace.execution_root().to_path_buf();
    let additional_directories = additional_directories_for_policy(execution, profile.spec.policy);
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

/// Keep the leading portion of a sanitized RPC error message inside the
/// 512-char `sanitize_runtime_error_text` operator-message budget while
/// leaving room for the operation, harness, code, and compatibility suffix.
const ACP_RPC_MESSAGE_OPERATOR_MAX_CHARS: usize = 240;

fn is_sensitive_credential_key(raw: &str) -> bool {
    let key = raw
        .trim_matches(|ch: char| {
            matches!(
                ch,
                '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | ',' | ';' | ':' | '='
            )
        })
        .trim_start_matches('-')
        .to_ascii_lowercase();
    if key.is_empty() {
        return false;
    }
    [
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "credential",
        "cookie",
        "apikey",
        "api_key",
        "api-key",
        "authorization",
        "bearer",
        "jwt",
        "oauth",
        "passphrase",
        "_key",
        "-key",
        "_auth",
        "-auth",
        "_cred",
        "-cred",
        "_pass",
        "-pass",
    ]
    .iter()
    .any(|needle| key.contains(needle))
        || matches!(
            key.as_str(),
            "key" | "keys" | "auth" | "cred" | "creds" | "pass"
        )
}

fn is_env_var_assignment(token: &str) -> bool {
    let Some((lhs, rhs)) = token.split_once('=') else {
        return false;
    };
    !rhs.is_empty()
        && lhs.contains('_')
        && lhs.bytes().any(|b| b.is_ascii_uppercase())
        && lhs
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn rpc_message_contains_sensitive_content(
    message: &str,
    registry: &holon_acp::AcpHarnessRegistry,
) -> bool {
    let lower = message.to_ascii_lowercase();

    // Never display RPC messages referencing any builtin profile's credential
    // env var (for example `CLAUDE_CODE_OAUTH_TOKEN` or `DEEPSEEK_API_KEY`).
    let mentions_builtin_credential_env = registry
        .names()
        .filter_map(|name| registry.get(name))
        .flat_map(|spec| spec.api_key_env.iter())
        .any(|env_name| {
            let env_lower = env_name.to_ascii_lowercase();
            !env_lower.is_empty() && lower.contains(&env_lower)
        });
    if mentions_builtin_credential_env {
        return true;
    }

    for raw_token in message.split_whitespace() {
        let token = raw_token.trim_matches(|ch: char| {
            matches!(
                ch,
                '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | ',' | ';'
            )
        });
        if token.is_empty() {
            continue;
        }
        if [
            "sk-",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "AIza",
            "eyJ",
        ]
        .iter()
        .any(|prefix| token.starts_with(prefix))
        {
            return true;
        }
        if is_sensitive_credential_key(token) || is_env_var_assignment(token) {
            return true;
        }
        if let Some((lhs, _rhs)) = token.split_once('=').or_else(|| token.split_once(':')) {
            if is_sensitive_credential_key(lhs) {
                return true;
            }
        }
    }

    false
}

fn format_rpc_message_for_operator(
    message: &str,
    registry: &holon_acp::AcpHarnessRegistry,
) -> Option<String> {
    let first_line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let sanitized = holon_domain::sanitize_runtime_error_text(first_line);
    if sanitized.is_empty() {
        return None;
    }
    if rpc_message_contains_sensitive_content(first_line, registry)
        || rpc_message_contains_sensitive_content(&sanitized, registry)
    {
        return Some("<redacted-sensitive-error-context>".into());
    }
    if sanitized.chars().count() <= ACP_RPC_MESSAGE_OPERATOR_MAX_CHARS {
        return Some(sanitized);
    }
    let mut bounded = String::with_capacity(ACP_RPC_MESSAGE_OPERATOR_MAX_CHARS + 4);
    bounded.extend(
        sanitized
            .chars()
            .take(ACP_RPC_MESSAGE_OPERATOR_MAX_CHARS.saturating_sub(1)),
    );
    bounded.push('…');
    Some(bounded)
}

fn acp_client_error_with_stderr(
    harness: &str,
    operation: &'static str,
    error: AcpError,
    stderr_tail: Option<String>,
) -> anyhow::Error {
    let registry = holon_acp::AcpHarnessRegistry::with_builtin_profiles();
    if let Some(spec) = registry
        .get(harness)
        .filter(|s| s.policy != HarnessPolicy::LegacyFlags)
    {
        // Adapter errors and stderr can echo secrets, including CLI credentials.
        if error.is_authentication_required() {
            use crate::runtime_error::{RuntimeError, RuntimeErrorDomain};
            let help = spec.auth_help.as_deref().unwrap_or_default();
            return RuntimeError::new(
                RuntimeErrorDomain::Runtime,
                "auth_error",
                format!("{operation}: ACP harness `{harness}` requires authentication; {help}"),
            )
            .into();
        }
        let reason = match &error {
            AcpError::Rpc { code, message, .. } => {
                match format_rpc_message_for_operator(message, &registry) {
                    Some(detail) => format!("RPC error {code}: {detail}"),
                    None => format!("RPC error {code}"),
                }
            }
            AcpError::Timeout { .. } => "timeout".into(),
            AcpError::Closed | AcpError::Transport(_) => "connection lost".into(),
            _ => "incompatible response or unsupported option".into(),
        };
        return anyhow!(
            "{operation}: ACP harness `{harness}`: {reason}; check `{}` and CLI compatibility (ACP v1)",
            spec.program
        );
    }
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
    if profile.spec.policy != HarnessPolicy::LegacyFlags {
        return acp_client_error(&profile.spec.name, operation, error);
    }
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

/// Only these advertised modes implement the required approval policy.
fn required_permission_mode(policy: HarnessPolicy, sandbox: SandboxMode) -> Option<&'static str> {
    match policy {
        HarnessPolicy::SandboxModeOption if sandbox == SandboxMode::ReadOnly => Some("read-only"),
        HarnessPolicy::SandboxModeOption => Some("workspace-write"),
        HarnessPolicy::DefaultApprovalOption => Some("default"),
        _ => None,
    }
}

fn session_meta(profile: &ResolvedProfile) -> Option<Map<String, Value>> {
    (profile.spec.policy == HarnessPolicy::LegacyFlags)
        .then(|| profile.spec.session_meta(&profile.session_options))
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
    let harness_auth_env = env
        .iter()
        .filter(|(key, _)| profile.spec.api_key_env.contains(key))
        .cloned()
        .collect::<Vec<_>>();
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
            error.context(format!(
                "start ACP harness `{}`; check installation and runtime.acp.profiles.{}.program",
                profile.spec.name, profile.spec.name
            ))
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

    let harness_auth_env = env
        .iter()
        .filter(|(key, _)| profile.spec.api_key_env.contains(key))
        .cloned()
        .collect::<Vec<_>>();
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

/// Per-resident-session gate for the sole §3.2 AgentHome `AGENTS.md`
/// over-budget maintenance reminder (#5914).
///
/// Consumed only when a `session/prompt` carrying the reminder is actually
/// initiated; constructing prompt blocks without sending does not consume it,
/// and rebuilding the resident session creates a fresh gate.
#[derive(Debug, Default)]
struct AcpAgentHomeBudgetReminder {
    consumed: bool,
}

impl AcpAgentHomeBudgetReminder {
    fn is_consumed(&self) -> bool {
        self.consumed
    }

    fn should_attach(&self, loaded: Option<&crate::types::LoadedAgentsMd>) -> bool {
        !self.consumed
            && loaded.is_some_and(crate::types::LoadedAgentsMd::agent_home_exceeds_file_budget)
    }

    fn mark_sent(&mut self) {
        self.consumed = true;
    }
}

/// Fixed, non-authorizing maintenance reminder attached as an independent text
/// block on a normal ACP `session/prompt` when this agent's own AgentHome
/// `AGENTS.md` strictly exceeds `AGENTS_MD_FILE_SOFT_LIMIT_CHARS` (#5914).
const ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER: &str = "[Holon maintenance notice: not a user task and grants no extra authority] \
Your own AgentHome `AGENTS.md` exceeds Holon's recommended character budget. \
When permitted by your current task and permissions, consider compacting your own AgentHome `AGENTS.md` to keep durable guidance concise.";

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
    agent_home_budget_reminder: AcpAgentHomeBudgetReminder,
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

fn execution_binding(
    execution: &EffectiveExecution,
    policy: HarnessPolicy,
) -> (String, Vec<String>) {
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
    let additional_dirs = additional_directories_for_policy(execution, policy);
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
    params.additional_directories = execution_binding(execution, profile.spec.policy).1;
    params.meta = session_meta(profile);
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
    params.additional_directories = execution_binding(execution, profile.spec.policy).1;
    params.meta = session_meta(profile);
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
    params.additional_directories = execution_binding(execution, profile.spec.policy).1;
    params.meta = session_meta(profile);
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
    include_agent_home_budget_reminder: bool,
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

    if include_agent_home_budget_reminder {
        blocks.push(ContentBlock::text(ACP_AGENT_HOME_AGENTS_MD_BUDGET_REMINDER));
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
            let existing = state.acp_session_state.as_ref().filter(|existing| {
                existing.acp_profile == profile && existing.resume_session_id == session_id
            });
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
        let (bound_execution_root, bound_additional_dirs) =
            execution_binding(execution, profile.spec.policy);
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
        let mut session = if let Some(persisted) = persisted.filter(|_| persisted_matches) {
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

        if let Some(mode) = required_permission_mode(profile.spec.policy, profile.sandbox) {
            if let Err(error) = client.select_permission_mode(&mut session, mode).await {
                reap_process(&process, group.as_ref()).await;
                return Err(acp_client_error(
                    &profile.spec.name,
                    "ACP permission mode negotiation failed",
                    error,
                )
                .context(format!(
                    "ACP adapter must advertise and confirm mode `{mode}`"
                )));
            }
        }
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
                .filter(|persisted| {
                    persisted.acp_profile == binding.profile
                        && persisted.resume_session_id == session.session_id
                })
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
                agent_home_budget_reminder: AcpAgentHomeBudgetReminder::default(),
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
        let mut implied_thinking = None;
        if let Some(model) = model_request.model.as_deref() {
            if profile.spec.policy != HarnessPolicy::LegacyFlags {
                let choices = session.model_info.model_choices();
                ensure!(
                    session.model_info.current_model_id() == Some(model)
                        || choices.iter().any(|choice| choice.id == model),
                    "ACP harness `{}` does not advertise requested model; available: {:?}",
                    profile.spec.name,
                    choices.iter().map(|c| &c.id).collect::<Vec<_>>()
                );
            }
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
                    Ok(SessionModelSelection::Confirmed) => {
                        // Only the client can confirm a normalized base. Keep
                        // the original model and explicit thinking requests intact.
                        if let Some((base, tier)) = model.rsplit_once('-') {
                            if session.model_info.current_model_id() == Some(base)
                                && session.model_info.thought_level_config_id().is_some()
                            {
                                implied_thinking = Some(tier.to_owned());
                            }
                        }
                        (AcpModelAttempt::Confirmed, None)
                    }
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
        let thinking_failure = if let Some(requested_thinking) = thinking_request
            .thinking_level
            .as_deref()
            .or(implied_thinking.as_deref())
        {
            if session.model_info.has_thinking_level_advertisement() {
                if profile.spec.policy != HarnessPolicy::LegacyFlags {
                    let choices = session.model_info.thinking_level_choices();
                    let wire =
                        holon_acp::resolve_thinking_level_wire_value(requested_thinking, &choices);
                    ensure!(
                        choices.iter().any(|choice| choice.value == wire),
                        "ACP harness `{}` does not advertise requested thinking level; available: {:?}",
                        profile.spec.name,
                        choices.iter().map(|c| &c.value).collect::<Vec<_>>()
                    );
                }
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
            } else if profile.spec.policy != HarnessPolicy::LegacyFlags {
                let error = anyhow!(
                    "ACP harness `{}` advertises no thought_level options for this model; omit thinking_level `{requested_thinking}`",
                    profile.spec.name
                );
                session.thinking_attempt = Some((
                    thinking_request,
                    AcpModelAttempt::Failed,
                    Some(error.to_string()),
                ));
                Some(error)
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
        // The connection rechecks permission mode in wire order at prompt
        // dispatch. Model metadata can already be stale at this point.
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

    /// Refresh and observe this agent's own AgentHome `AGENTS.md` layer without
    /// touching `user_global`, workspace layers, or native `WARN` deduplication.
    /// Returns `None` when the file count cannot be reliably observed.
    async fn observe_agent_home_agents_md(&self) -> Option<crate::types::LoadedAgentsMd> {
        let agent_home = self.agent_home();
        match tokio::task::spawn_blocking(move || {
            crate::agents_md::load_agent_agents_md(&agent_home)
        })
        .await
        {
            Ok(Ok((agent_source, agent_status))) => Some(crate::types::LoadedAgentsMd {
                agent_source,
                agent_status,
                ..Default::default()
            }),
            Ok(Err(error)) => {
                tracing::debug!(
                    error = %error,
                    "skipping ACP agent_home AGENTS.md budget reminder because file count is unavailable"
                );
                None
            }
            Err(error) => {
                tracing::debug!(
                    error = %error,
                    "skipping ACP agent_home AGENTS.md budget reminder because background read failed"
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
        let include_agent_home_budget_reminder =
            if !session.agent_home_budget_reminder.is_consumed() {
                let observed = self.observe_agent_home_agents_md().await;
                session
                    .agent_home_budget_reminder
                    .should_attach(observed.as_ref())
            } else {
                false
            };
        let mut updates = Vec::new();
        let mut live = AcpLiveProgress::new(agent_id, &session_id, turn);
        // A failed prompt can still be queued by the peer. Keep the resume
        // credential off disk while the result is uncertain, including when
        // the driving future is dropped before cancellation can settle.
        let quarantine = profile.spec.policy != HarnessPolicy::LegacyFlags;
        if quarantine {
            if let Err(error) = self.clear_acp_session_state().await {
                control.cancel_and_reap().await;
                return Err(error.context("isolate ACP session before prompt"));
            }
        }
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
                    include_agent_home_budget_reminder,
                );
                if include_agent_home_budget_reminder && !cancel.is_cancelled() {
                    session.agent_home_budget_reminder.mark_sent();
                }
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
                return Err(
                    error.context("persisting ACP conversation progress; prompt outcome uncertain")
                );
            }
        };

        if let Outcome::Settled(Err(error @ holon_acp::AcpError::PermissionModeChanged { .. })) =
            &outcome
        {
            self.clear_live_acp_model();
            control.cancel_and_reap().await;
            return Err(anyhow!("ACP harness `{}`: {error}", profile.spec.name));
        }
        let projection = project_updates(&updates);
        let stop_reason = match &outcome {
            Outcome::Settled(Ok(result)) => stop_reason_label(&result.stop_reason).to_string(),
            Outcome::Settled(Err(_)) => "acp_error".to_string(),
            Outcome::Cancelled => "cancelled".to_string(),
        };
        if quarantine
            && matches!(&outcome, Outcome::Settled(Ok(result)) if matches!(result.stop_reason, StopReason::Cancelled))
        {
            self.clear_live_acp_model();
            control.cancel_and_reap().await;
            return Err(anyhow!(
                "ACP prompt cancelled; outcome uncertain, session isolated"
            ));
        }
        if !matches!(&outcome, Outcome::Settled(Ok(_))) {
            control.cancel_and_reap().await;
        } else if quarantine {
            let (root, dirs) = execution_binding(execution, profile.spec.policy);
            if let Err(error) = self
                .persist_acp_session_state(
                    &binding.profile,
                    &session_id,
                    &root,
                    &dirs,
                    session.model_info.current_model_id().map(str::to_owned),
                    session
                        .model_info
                        .current_thinking_level()
                        .map(str::to_owned),
                )
                .await
            {
                self.clear_live_acp_model();
                control.cancel_and_reap().await;
                return Err(error.context("persist settled ACP session"));
            }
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
                    "ACP session/prompt failed; outcome uncertain, do not automatically retry",
                    error,
                    stderr,
                ));
            }
            Outcome::Cancelled => {
                self.clear_live_acp_model();
                return Err(anyhow!(
                    "ACP turn cancelled before the harness settled; outcome uncertain"
                ));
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
#[path = "acp/real_agy_smoke_tests.rs"]
pub(super) mod real_agy_smoke;

#[cfg(all(test, holon_lib_test_shard = "a"))]
use real_agy_smoke::{observe_session_path, SessionPath};

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod acp_driver_tests;

#[cfg(all(test, holon_lib_test_shard = "a"))]
mod temp_dir_tests;
