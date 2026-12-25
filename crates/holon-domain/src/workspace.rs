use crate::execution_types::{
    WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind, WorkspaceUsageIntent,
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceEntry {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_agent_id: Option<String>,
    pub workspace_anchor: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WorkspaceEntry {
    pub fn new(
        workspace_id: impl Into<String>,
        workspace_anchor: PathBuf,
        repo_name: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            workspace_id: workspace_id.into(),
            workspace_alias: None,
            workspace_kind: None,
            owner_agent_id: None,
            workspace_anchor,
            repo_name,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Typed metadata for workspace projections, replacing untyped `serde_json::Value`.
/// Uses `untagged` serde for backward compatibility with previously serialized JSON.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum WorkspaceProjectionMetadata {
    ManagedWorktree(ManagedWorktreeProjectionMetadata),
    ExistingGitWorktree(ExistingGitWorktreeProjectionMetadata),
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ManagedWorktreeProjectionMetadata {
    pub original_cwd: PathBuf,
    pub original_branch: String,
    pub worktree_path: PathBuf,
    pub worktree_branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ExistingGitWorktreeProjectionMetadata {
    pub worktree_root: PathBuf,
}

/// Unified per-workspace info returned by the workspace state snapshot.
/// Replaces the previous fragmented fields (`attached_workspaces`,
/// `workspace_entries`, `active_workspace_entry`, `worktree_session`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentWorkspaceInfo {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    pub is_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_kind: Option<WorkspaceProjectionKind>,
    /// Non-exclusive usage intent (`read` or `write`). Absent only on legacy
    /// server payloads or inactive workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<WorkspaceUsageIntent>,
    /// Explicitly `Some(false)` for active projections on non-exclusive
    /// servers. Absent on legacy servers or inactive workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
    /// Effective workspace access derived from current grants and policy,
    /// independent of usage intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_access: Option<WorkspaceEffectiveAccess>,
    /// Legacy compatibility field: emitted only as `shared_read` for read-only
    /// selections; never emitted as `exclusive_write` by non-exclusive servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeInfo>,
}

/// Worktree details merged from `projection_metadata` and `worktree_session`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_cwd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ActiveWorkspaceEntry {
    pub workspace_id: String,
    pub workspace_anchor: PathBuf,
    pub execution_root_id: String,
    pub execution_root: PathBuf,
    pub projection_kind: WorkspaceProjectionKind,
    pub access_mode: WorkspaceAccessMode,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_metadata: Option<WorkspaceProjectionMetadata>,
}

impl ActiveWorkspaceEntry {
    pub fn without_projection_metadata(mut self) -> Self {
        self.projection_metadata = None;
        self
    }

    pub fn usage_intent(&self) -> WorkspaceUsageIntent {
        self.access_mode.usage_intent()
    }
}

/// Public wire/tool view of an agent's active workspace projection.
///
/// Exposes `intent: read|write`, `exclusive: false`, and independent
/// `effective_access` without advertising legacy `exclusive_write` as a new
/// write response, while still decoding legacy server payloads that only sent
/// `access_mode`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceActiveProjection {
    pub workspace_id: String,
    pub workspace_anchor: PathBuf,
    pub execution_root_id: String,
    pub execution_root: PathBuf,
    pub projection_kind: WorkspaceProjectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<WorkspaceUsageIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_access: Option<WorkspaceEffectiveAccess>,
    /// Legacy compatibility field: emitted only as `shared_read` for read-only
    /// selections; never emitted as `exclusive_write` by non-exclusive servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<WorkspaceAccessMode>,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_metadata: Option<WorkspaceProjectionMetadata>,
}

impl WorkspaceActiveProjection {
    pub fn from_active_entry(
        entry: &ActiveWorkspaceEntry,
        effective_access: WorkspaceEffectiveAccess,
    ) -> Self {
        let intent = entry.usage_intent();
        Self {
            workspace_id: entry.workspace_id.clone(),
            workspace_anchor: entry.workspace_anchor.clone(),
            execution_root_id: entry.execution_root_id.clone(),
            execution_root: entry.execution_root.clone(),
            projection_kind: entry.projection_kind,
            intent: Some(intent),
            exclusive: Some(false),
            effective_access: Some(effective_access),
            access_mode: intent.to_wire_legacy_access_mode(),
            cwd: entry.cwd.clone(),
            occupancy_id: entry.occupancy_id.clone(),
            projection_metadata: entry.projection_metadata.clone(),
        }
    }

    pub fn resolved_intent(&self) -> Option<WorkspaceUsageIntent> {
        self.intent
            .or_else(|| self.access_mode.map(WorkspaceAccessMode::usage_intent))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceUsageCompletenessKind {
    Complete,
    Incomplete,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceUsageReasonView {
    ActiveSelection {
        execution_root_id: String,
        projection_kind: WorkspaceProjectionKind,
        intent: WorkspaceUsageIntent,
        exclusive: bool,
    },
    LegacyWorktreeSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<PathBuf>,
    },
    NonterminalTask {
        task_id: String,
        task_kind: String,
        status: String,
    },
    InFlightExecution {
        execution_id: String,
        source: String,
        state: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceUsageHolderView {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_generation: Option<String>,
    /// Non-exclusive usage intent (`read` or `write`). Never grants access.
    pub intent: WorkspaceUsageIntent,
    /// Always `false`: writes are non-exclusive and concurrent authorized
    /// writers may interfere; use separate worktrees when isolation matters.
    pub exclusive: bool,
    pub reasons: Vec<WorkspaceUsageReasonView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceRootUsageView {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_root_id: Option<String>,
    pub completeness: WorkspaceUsageCompletenessKind,
    /// Always `false` under non-exclusive multi-writer semantics.
    pub exclusive: bool,
    pub holders: Vec<WorkspaceUsageHolderView>,
    #[serde(default)]
    pub redacted_holder_count: usize,
    #[serde(default)]
    pub has_redacted_write_intent: bool,
    #[serde(default)]
    pub uncertainty_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertainty_kinds: Vec<String>,
    /// Advisory warning when multiple writers share this root; never blocks
    /// or requires confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_write_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceOccupancyRecord {
    pub occupancy_id: String,
    pub execution_root_id: String,
    pub workspace_id: String,
    pub holder_agent_id: String,
    pub access_mode: WorkspaceAccessMode,
    pub acquired_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<DateTime<Utc>>,
}

/// Durable registry entry mapping an `execution_root_id` to its filesystem
/// path. Independent of any agent's `active_workspace_entry`, so links
/// remain resolvable after the agent switches roots.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ExecutionRootEntry {
    pub execution_root_id: String,
    pub workspace_id: String,
    pub filesystem_path: PathBuf,
    pub root_kind: WorkspaceProjectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeArtifactMetadata>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeProvenance {
    RuntimeCreated,
    Discovered,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeAvailability {
    Available,
    Removed,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorktreeCleanupEvidence {
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub inspected_at: DateTime<Utc>,
}

/// Identity collected when registering both the checkout and its Git
/// administrative state. A Git path or branch can be reused by a new checkout.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorktreeGeneration {
    pub token: String,
    pub checkout_birth: DateTime<Utc>,
    pub repository_birth: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorktreeArtifactMetadata {
    pub provenance: WorktreeProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_by_agent_id: Option<String>,
    /// Creating agent's identity generation captured at registration. Reclaim
    /// retains it with the registration provenance while validating the current
    /// Git identity and authorized owner before removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_by_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorized_agent_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default)]
    pub detached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_common_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<WorktreeGeneration>,
    /// A generation token for historical cleanup, or a non-replayable
    /// `explicit:` operation ID (never proof of the original checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal_intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cleanup: Option<WorktreeCleanupEvidence>,
    /// Live availability observed during state inspection (`available`,
    /// `removed`, or `unavailable`). Persisted registrations leave this `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<WorktreeAvailability>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorktreeSession {
    pub original_cwd: PathBuf,
    pub original_branch: String,
    pub worktree_path: PathBuf,
    pub worktree_branch: String,
}
