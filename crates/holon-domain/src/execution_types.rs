use clap::ValueEnum;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionBackendKind {
    #[serde(alias = "local")]
    HostLocal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionProfile {
    pub backend: ExecutionBackendKind,
    pub process_execution_exposed: bool,
    pub allow_background_tasks: bool,
    pub supports_managed_worktrees: bool,
}

impl Default for ExecutionProfile {
    fn default() -> Self {
        Self {
            backend: ExecutionBackendKind::HostLocal,
            process_execution_exposed: true,
            allow_background_tasks: true,
            supports_managed_worktrees: true,
        }
    }
}

impl ExecutionProfile {
    pub fn policy_snapshot(&self) -> ExecutionPolicySnapshot {
        match self.backend {
            ExecutionBackendKind::HostLocal => ExecutionPolicySnapshot {
                backend: self.backend,
                process_execution_exposed: self.process_execution_exposed,
                managed_worktree_supported: self.supports_managed_worktrees,
                resource_authority: ResourceAuthoritySnapshot {
                    message_ingress: ExecutionGuaranteeLevel::HardEnforced,
                    agent_state: ExecutionGuaranteeLevel::HardEnforced,
                    control_plane: ExecutionGuaranteeLevel::HardEnforced,
                    workspace_projection: ExecutionGuaranteeLevel::HardEnforced,
                    process_execution: ExecutionGuaranteeLevel::RuntimeShaped,
                },
                process_execution: ProcessExecutionCapabilitySnapshot {
                    cwd_rooting: ExecutionGuaranteeLevel::RuntimeShaped,
                    projection_rooting: ExecutionGuaranteeLevel::HardEnforced,
                    path_confinement: ExecutionGuaranteeLevel::NotEnforced,
                    write_confinement: ExecutionGuaranteeLevel::NotEnforced,
                    network_confinement: ExecutionGuaranteeLevel::NotEnforced,
                    secret_isolation: ExecutionGuaranteeLevel::NotEnforced,
                    child_process_containment: ExecutionGuaranteeLevel::NotEnforced,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionGuaranteeLevel {
    HardEnforced,
    RuntimeShaped,
    NotEnforced,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceAuthoritySnapshot {
    pub message_ingress: ExecutionGuaranteeLevel,
    pub agent_state: ExecutionGuaranteeLevel,
    pub control_plane: ExecutionGuaranteeLevel,
    pub workspace_projection: ExecutionGuaranteeLevel,
    pub process_execution: ExecutionGuaranteeLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessExecutionCapabilitySnapshot {
    pub cwd_rooting: ExecutionGuaranteeLevel,
    pub projection_rooting: ExecutionGuaranteeLevel,
    pub path_confinement: ExecutionGuaranteeLevel,
    pub write_confinement: ExecutionGuaranteeLevel,
    pub network_confinement: ExecutionGuaranteeLevel,
    pub secret_isolation: ExecutionGuaranteeLevel,
    pub child_process_containment: ExecutionGuaranteeLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionPolicySnapshot {
    pub backend: ExecutionBackendKind,
    pub process_execution_exposed: bool,
    pub managed_worktree_supported: bool,
    pub resource_authority: ResourceAuthoritySnapshot,
    pub process_execution: ProcessExecutionCapabilitySnapshot,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    JsonSchema,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceProjectionKind {
    CanonicalRoot,
    GitWorktreeRoot,
}

#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    JsonSchema,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAccessMode {
    SharedRead,
    ExclusiveWrite,
}

/// Advisory warning emitted when multiple writers share the same execution root.
///
/// Writes are non-exclusive and can interfere; callers that need filesystem
/// isolation should create a separate worktree.
pub const WORKSPACE_CONCURRENT_WRITE_WARNING: &str =
    "multiple writers share this execution root; writes are non-exclusive and can interfere—create a separate worktree with CreateWorktree (or `holon workspace worktree create`) when isolation matters";

/// Guidance returned when an online caller requests exclusive write semantics.
pub const WORKSPACE_EXCLUSIVITY_REMOVED_GUIDANCE: &str =
    "exclusive write locking is no longer supported; use non-exclusive write (`intent: \"write\"`, `exclusive: false`) — noting that concurrent writers can interfere — or create a separate worktree with `CreateWorktree` (`holon workspace worktree create`) when isolation matters";

/// Explicit capability proof advertised by a Holon server that implements
/// non-exclusive multi-writer workspace semantics (#5844).
///
/// Clients must never infer non-exclusive multi-writer support from the
/// absence of this object or from route existence alone.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceCapabilities {
    /// True when multiple authorized writers may concurrently select and write
    /// to the same execution root without write-lock exclusion.
    pub non_exclusive_write: bool,
    /// True when usage views expose `intent: read|write`, `exclusive: false`,
    /// and independent `effective_access`.
    pub usage_intent_surface: bool,
}

impl WorkspaceCapabilities {
    pub const fn current() -> Self {
        Self {
            non_exclusive_write: true,
            usage_intent_surface: true,
        }
    }
}

/// Client-side classification of a server's workspace write-exclusivity semantics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceServerSemantics {
    /// Server explicitly proved `workspace_capabilities.non_exclusive_write == true`.
    NonExclusiveMultiWriter,
    /// Server omitted non-exclusive capability proof (or advertised `false`) and
    /// exposed legacy exclusive/occupancy semantics.
    LegacyExclusive,
    /// Server omitted non-exclusive capability proof and its write semantics
    /// cannot be verified.
    Unknown,
}

/// Non-exclusive usage intent derived from a workspace selection, task, or execution.
///
/// Intent describes what a holder plans to do on a root; it never grants access
/// and never elevates a read-only or missing authorization.
#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    JsonSchema,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceUsageIntent {
    Read,
    Write,
}

impl WorkspaceUsageIntent {
    /// Merge intents from multiple reference reasons for the same holder on a root.
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Write, _) | (_, Self::Write) => Self::Write,
            (Self::Read, Self::Read) => Self::Read,
        }
    }

    /// Map usage intent to the zero-schema-change persisted `WorkspaceAccessMode`
    /// storage representation (`agent_states.payload_json`).
    ///
    /// Never emit `ExclusiveWrite` in new online write responses; use
    /// `intent: read|write` with `exclusive: false` and independent
    /// `effective_access` instead.
    pub fn to_persisted_access_mode(self) -> WorkspaceAccessMode {
        match self {
            Self::Read => WorkspaceAccessMode::SharedRead,
            Self::Write => WorkspaceAccessMode::ExclusiveWrite,
        }
    }

    /// Legacy compatibility `access_mode` value for online responses:
    /// preserves `shared_read` for read-only selections and omits the legacy
    /// `exclusive_write` enum for write selections.
    pub fn to_wire_legacy_access_mode(self) -> Option<WorkspaceAccessMode> {
        match self {
            Self::Read => Some(WorkspaceAccessMode::SharedRead),
            Self::Write => None,
        }
    }
}

/// Effective workspace access derived from current grants and execution policy.
///
/// Missing authorization (`Unauthorized`) never defaults to write, and intent
/// can only narrow access — never elevate `Unauthorized` or `ReadOnly`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEffectiveAccess {
    Unauthorized,
    ReadOnly,
    ReadWrite,
}

impl WorkspaceEffectiveAccess {
    pub fn from_access_mode(mode: Option<WorkspaceAccessMode>) -> Self {
        match mode {
            Some(WorkspaceAccessMode::ExclusiveWrite) => Self::ReadWrite,
            Some(WorkspaceAccessMode::SharedRead) => Self::ReadOnly,
            None => Self::Unauthorized,
        }
    }

    pub fn allows_read(self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadWrite)
    }

    pub fn allows_write(self) -> bool {
        matches!(self, Self::ReadWrite)
    }

    pub fn cap_to_read_only(self) -> Self {
        match self {
            Self::ReadWrite => Self::ReadOnly,
            Self::ReadOnly => Self::ReadOnly,
            Self::Unauthorized => Self::Unauthorized,
        }
    }

    /// Apply a declared usage intent under the current grant ceiling.
    ///
    /// A `Read` intent narrows a writable grant to `ReadOnly`, while a `Write`
    /// intent can never elevate `ReadOnly` or `Unauthorized`.
    pub fn apply_intent(self, intent: Option<WorkspaceUsageIntent>) -> Self {
        match (self, intent) {
            (Self::ReadWrite, Some(WorkspaceUsageIntent::Read)) => Self::ReadOnly,
            (other, _) => other,
        }
    }

    /// Apply an execution-policy ceiling (for example a read-only sandbox).
    pub fn with_policy_ceiling(self, policy_allows_write: bool) -> Self {
        if policy_allows_write {
            self
        } else {
            self.cap_to_read_only()
        }
    }

    pub fn to_legacy_access_mode(self) -> Option<WorkspaceAccessMode> {
        match self {
            Self::ReadWrite => Some(WorkspaceAccessMode::ExclusiveWrite),
            Self::ReadOnly => Some(WorkspaceAccessMode::SharedRead),
            Self::Unauthorized => None,
        }
    }
}

impl WorkspaceAccessMode {
    pub fn allows_write(self) -> bool {
        matches!(self, Self::ExclusiveWrite)
    }

    pub fn usage_intent(self) -> WorkspaceUsageIntent {
        match self {
            Self::SharedRead => WorkspaceUsageIntent::Read,
            Self::ExclusiveWrite => WorkspaceUsageIntent::Write,
        }
    }

    pub fn effective_access(mode: Option<Self>) -> WorkspaceEffectiveAccess {
        WorkspaceEffectiveAccess::from_access_mode(mode)
    }
}

pub fn execution_backend_label(value: ExecutionBackendKind) -> &'static str {
    match value {
        ExecutionBackendKind::HostLocal => "host_local",
    }
}

pub fn workspace_projection_kind_label(value: WorkspaceProjectionKind) -> &'static str {
    match value {
        WorkspaceProjectionKind::CanonicalRoot => "canonical_root",
        WorkspaceProjectionKind::GitWorktreeRoot => "git_worktree_root",
    }
}

pub fn workspace_projection_label(value: Option<WorkspaceProjectionKind>) -> &'static str {
    value.map(workspace_projection_kind_label).unwrap_or("none")
}

pub fn workspace_access_mode_kind_label(value: WorkspaceAccessMode) -> &'static str {
    match value {
        WorkspaceAccessMode::SharedRead => "shared_read",
        WorkspaceAccessMode::ExclusiveWrite => "exclusive_write",
    }
}

pub fn workspace_access_mode_label(value: Option<WorkspaceAccessMode>) -> &'static str {
    value
        .map(workspace_access_mode_kind_label)
        .unwrap_or("none")
}

pub fn workspace_usage_intent_label(value: WorkspaceUsageIntent) -> &'static str {
    match value {
        WorkspaceUsageIntent::Read => "read",
        WorkspaceUsageIntent::Write => "write",
    }
}

pub fn workspace_effective_access_label(value: WorkspaceEffectiveAccess) -> &'static str {
    match value {
        WorkspaceEffectiveAccess::Unauthorized => "unauthorized",
        WorkspaceEffectiveAccess::ReadOnly => "read_only",
        WorkspaceEffectiveAccess::ReadWrite => "read_write",
    }
}

pub fn execution_guarantee_label(value: ExecutionGuaranteeLevel) -> &'static str {
    match value {
        ExecutionGuaranteeLevel::HardEnforced => "hard_enforced",
        ExecutionGuaranteeLevel::RuntimeShaped => "runtime_shaped",
        ExecutionGuaranteeLevel::NotEnforced => "not_enforced",
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExecutionSnapshot {
    pub profile: ExecutionProfile,
    pub policy: ExecutionPolicySnapshot,
    /// All attached workspaces with their path information
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_workspaces: Vec<(String, PathBuf)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub workspace_anchor: PathBuf,
    pub execution_root: PathBuf,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_kind: Option<WorkspaceProjectionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_roots: Vec<ExecutionRootRef>,
}

/// Lightweight reference to an execution root, used by the provider turn
/// resolver to resolve historical `?root=` parameters in `workspace://` URIs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionRootRef {
    pub execution_root_id: String,
    pub workspace_id: String,
    pub filesystem_path: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
struct ExecutionSnapshotSerde {
    pub profile: ExecutionProfile,
    #[serde(default)]
    pub policy: Option<ExecutionPolicySnapshot>,
    #[serde(default)]
    pub attached_workspaces: Vec<(String, PathBuf)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub workspace_anchor: PathBuf,
    pub execution_root: PathBuf,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_kind: Option<WorkspaceProjectionKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_roots: Vec<ExecutionRootRef>,
}

impl<'de> Deserialize<'de> for ExecutionSnapshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let snapshot = ExecutionSnapshotSerde::deserialize(deserializer)?;
        let policy = snapshot
            .policy
            .unwrap_or_else(|| snapshot.profile.policy_snapshot());
        Ok(Self {
            profile: snapshot.profile,
            attached_workspaces: snapshot.attached_workspaces,
            policy,
            workspace_id: snapshot.workspace_id,
            workspace_anchor: snapshot.workspace_anchor,
            execution_root: snapshot.execution_root,
            cwd: snapshot.cwd,
            execution_root_id: snapshot.execution_root_id,
            projection_kind: snapshot.projection_kind,
            access_mode: snapshot.access_mode,
            worktree_root: snapshot.worktree_root,
            execution_roots: snapshot.execution_roots,
        })
    }
}
