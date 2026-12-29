//! Derived workspace usage view and display projection (#5840).
//!
//! Computes a targeted usage view for a workspace, execution root, and optional
//! root/holder generation inside one consistent SQLite read snapshot without
//! introducing a new occupancy table, heartbeat, or long-lived lease.
//!
//! Three factual sources are coalesced:
//! 1. Active selections (`agent_states.active_workspace_entry` + legacy
//!    `worktree_session` path references) — passive attachments and historical
//!    `workspace_occupancies` rows are ignored.
//! 2. Nonterminal tasks (`tasks` with status in `queued`, `running`,
//!    `cancelling`).
//! 3. In-flight or unconfirmed-exit executions (`agent_states.current_run_id`,
//!    non-terminal `turn_records`, open `execution_protocol_attempts`, pending
//!    `tool_executions`, and optional live runtime execution observations).
//!
//! Unknown exit, unknown association, unknown holder incarnation, unknown root
//! generation, or malformed evidence are reported explicitly as `Incomplete`
//! and never collapsed to an empty usage view.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

use crate::{
    runtime_db::RuntimeDb,
    system::{WorkspaceAccessMode, WorkspaceProjectionKind, WorkspaceUsageIntent},
    types::{
        is_terminal_task_status, ActiveWorkspaceEntry, AgentIdentityRecord, AgentRegistryStatus,
        AgentState, AgentVisibility, ExecutionRootEntry, TaskKind, TaskRecord, TaskStatus,
    },
};

/// Targeted scope for deriving workspace usage inside one consistent snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceUsageQuery {
    pub workspace_id: String,
    pub execution_root_id: Option<String>,
    pub root_generation: Option<String>,
    pub holder_agent_id: Option<String>,
    pub holder_incarnation: Option<u64>,
}

impl WorkspaceUsageQuery {
    pub(crate) fn for_workspace(workspace_id: impl Into<String>) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            execution_root_id: None,
            root_generation: None,
            holder_agent_id: None,
            holder_incarnation: None,
        }
    }

    pub(crate) fn with_execution_root(mut self, execution_root_id: impl Into<String>) -> Self {
        self.execution_root_id = Some(execution_root_id.into());
        self
    }

    pub(crate) fn with_root_generation(mut self, generation_token: impl Into<String>) -> Self {
        self.root_generation = Some(generation_token.into());
        self
    }

    pub(crate) fn with_holder(
        mut self,
        agent_id: impl Into<String>,
        incarnation: Option<u64>,
    ) -> Self {
        self.holder_agent_id = Some(agent_id.into());
        self.holder_incarnation = incarnation;
        self
    }
}

/// Live execution state supplied by in-memory runtime observers alongside
/// durable SQLite facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WorkspaceExecutionState {
    Running,
    Cancelling,
    ExitUnknown,
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceExecutionObservation {
    pub execution_id: String,
    pub holder_agent_id: String,
    pub holder_incarnation: Option<u64>,
    pub workspace_id: Option<String>,
    pub execution_root_id: Option<String>,
    pub root_generation: Option<String>,
    pub execution_root_path: Option<PathBuf>,
    pub intent: Option<WorkspaceUsageIntent>,
    pub state: WorkspaceExecutionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WorkspaceUsageCompleteness {
    Complete,
    Incomplete,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct WorkspaceUsageHolderIdentity {
    pub agent_id: String,
    pub incarnation: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WorkspaceExecutionSource {
    LiveObservation,
    DurableRun,
    DurableTurn,
    DurableAttempt,
    DurablePendingTool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WorkspaceUsageReason {
    ActiveSelection {
        execution_root_id: String,
        projection_kind: WorkspaceProjectionKind,
        access_mode: WorkspaceAccessMode,
    },
    LegacyWorktreeSession {
        worktree_path: PathBuf,
    },
    NonterminalTask {
        task_id: String,
        kind: String,
        status: String,
        child_agent_id: Option<String>,
    },
    InFlightExecution {
        execution_id: String,
        source: WorkspaceExecutionSource,
        state: WorkspaceExecutionState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WorkspaceUsageUncertainty {
    ExecutionExitUnknown {
        execution_id: String,
        holder_agent_id: String,
        holder_incarnation: Option<u64>,
        execution_root_id: Option<String>,
    },
    ExecutionAssociationUnknown {
        execution_id: String,
        source: WorkspaceExecutionSource,
        holder_agent_id: String,
        holder_incarnation: Option<u64>,
    },
    HolderIncarnationUnknown {
        holder_agent_id: String,
        source: String,
        record_id: String,
    },
    RootGenerationUnknown {
        execution_root_id: Option<String>,
        source: String,
        record_id: String,
    },
    MalformedEvidence {
        source: String,
        record_id: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceUsageHolder {
    pub holder: WorkspaceUsageHolderIdentity,
    pub workspace_id: String,
    pub execution_root_id: Option<String>,
    pub execution_root_path: Option<PathBuf>,
    pub root_generation: Option<String>,
    pub intent: WorkspaceUsageIntent,
    pub reasons: Vec<WorkspaceUsageReason>,
    pub visibility: Option<AgentVisibility>,
}

/// Internal safety usage view derived from current durable facts and optional
/// live execution observations inside one consistent snapshot.
///
/// Never applies external visibility filtering so cleanup and handoff checks
/// always observe private/child/deleting holders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceUsageView {
    pub query: WorkspaceUsageQuery,
    pub completeness: WorkspaceUsageCompleteness,
    pub holders: Vec<WorkspaceUsageHolder>,
    pub uncertainties: Vec<WorkspaceUsageUncertainty>,
}

impl WorkspaceUsageView {
    pub(crate) fn is_complete(&self) -> bool {
        self.completeness == WorkspaceUsageCompleteness::Complete
    }

    pub(crate) fn is_in_use(&self) -> bool {
        !self.holders.is_empty()
    }

    /// True only when no holder references the queried scope AND the snapshot
    /// is complete. Unknown exit/association never collapses to unused.
    pub(crate) fn is_proven_unused(&self) -> bool {
        self.holders.is_empty() && self.is_complete()
    }

    pub(crate) fn has_other_holders(&self, agent_id: &str, incarnation: Option<u64>) -> bool {
        self.holders.iter().any(|entry| {
            entry.holder.agent_id != agent_id
                || (incarnation.is_some() && entry.holder.incarnation != incarnation)
        })
    }

    /// Project this internal usage view for an external or display caller
    /// without mutating or weakening the underlying safety view.
    pub(crate) fn project_for_display(
        &self,
        policy: &WorkspaceUsageDisplayPolicy,
    ) -> WorkspaceUsageDisplayView {
        let workspace_authorized = policy.can_view_workspace_paths(&self.query.workspace_id);
        let mut visible_holders = Vec::new();
        let mut redacted_holder_count = 0usize;
        let mut has_redacted_write_intent = false;

        for holder in &self.holders {
            if policy.can_view_holder(holder) {
                let execution_root_path = workspace_authorized
                    .then(|| holder.execution_root_path.clone())
                    .flatten();
                let reasons = holder
                    .reasons
                    .iter()
                    .map(|reason| sanitize_reason_for_display(reason, workspace_authorized, policy))
                    .collect();
                visible_holders.push(WorkspaceUsageDisplayHolder {
                    holder: holder.holder.clone(),
                    workspace_id: holder.workspace_id.clone(),
                    execution_root_id: holder.execution_root_id.clone(),
                    execution_root_path,
                    root_generation: holder.root_generation.clone(),
                    intent: holder.intent,
                    reasons,
                });
            } else {
                redacted_holder_count += 1;
                if holder.intent == WorkspaceUsageIntent::Write {
                    has_redacted_write_intent = true;
                }
            }
        }

        let uncertainty_kinds = self
            .uncertainties
            .iter()
            .map(uncertainty_kind_label)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        WorkspaceUsageDisplayView {
            workspace_id: self.query.workspace_id.clone(),
            execution_root_id: self.query.execution_root_id.clone(),
            root_generation: self.query.root_generation.clone(),
            completeness: self.completeness,
            holders: visible_holders,
            redacted_holder_count,
            has_redacted_write_intent,
            uncertainty_count: self.uncertainties.len(),
            uncertainty_kinds,
        }
    }
}

/// Display visibility policy applied only when projecting a usage view for an
/// external caller. Internal safety checks never use this policy.
#[derive(Debug, Clone, Default)]
pub(crate) struct WorkspaceUsageDisplayPolicy {
    pub viewer_agent_id: Option<String>,
    pub allow_public_holders: bool,
    pub explicitly_visible_agents: HashSet<String>,
    pub authorized_workspace_ids: HashSet<String>,
    pub include_paths: bool,
}

impl WorkspaceUsageDisplayPolicy {
    pub(crate) fn for_agent(
        viewer_agent_id: impl Into<String>,
        attached_workspaces: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            viewer_agent_id: Some(viewer_agent_id.into()),
            allow_public_holders: true,
            explicitly_visible_agents: HashSet::new(),
            authorized_workspace_ids: attached_workspaces.into_iter().collect(),
            include_paths: true,
        }
    }

    pub(crate) fn for_public_surface(
        authorized_workspace_ids: impl IntoIterator<Item = String>,
        include_paths: bool,
    ) -> Self {
        Self {
            viewer_agent_id: None,
            allow_public_holders: true,
            explicitly_visible_agents: HashSet::new(),
            authorized_workspace_ids: authorized_workspace_ids.into_iter().collect(),
            include_paths,
        }
    }

    fn can_view_workspace_paths(&self, workspace_id: &str) -> bool {
        self.include_paths && self.authorized_workspace_ids.contains(workspace_id)
    }

    fn can_view_agent_id(&self, agent_id: &str, visibility: Option<AgentVisibility>) -> bool {
        if self.viewer_agent_id.as_deref() == Some(agent_id) {
            return true;
        }
        if self.explicitly_visible_agents.contains(agent_id) {
            return true;
        }
        self.allow_public_holders && visibility == Some(AgentVisibility::Public)
    }

    fn can_view_holder(&self, holder: &WorkspaceUsageHolder) -> bool {
        if !self.authorized_workspace_ids.contains(&holder.workspace_id)
            && self.viewer_agent_id.as_deref() != Some(holder.holder.agent_id.as_str())
        {
            return false;
        }
        self.can_view_agent_id(&holder.holder.agent_id, holder.visibility)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceUsageDisplayHolder {
    pub holder: WorkspaceUsageHolderIdentity,
    pub workspace_id: String,
    pub execution_root_id: Option<String>,
    pub execution_root_path: Option<PathBuf>,
    pub root_generation: Option<String>,
    pub intent: WorkspaceUsageIntent,
    pub reasons: Vec<WorkspaceUsageDisplayReason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceUsageDisplayReason {
    ActiveSelection {
        execution_root_id: String,
        projection_kind: WorkspaceProjectionKind,
        intent: WorkspaceUsageIntent,
    },
    LegacyWorktreeSession {
        worktree_path: Option<PathBuf>,
    },
    NonterminalTask {
        task_id: String,
        kind: String,
        status: String,
    },
    InFlightExecution {
        execution_id: String,
        source: WorkspaceExecutionSource,
        state: WorkspaceExecutionState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceUsageDisplayView {
    pub workspace_id: String,
    pub execution_root_id: Option<String>,
    pub root_generation: Option<String>,
    pub completeness: WorkspaceUsageCompleteness,
    pub holders: Vec<WorkspaceUsageDisplayHolder>,
    pub redacted_holder_count: usize,
    pub has_redacted_write_intent: bool,
    pub uncertainty_count: usize,
    pub uncertainty_kinds: Vec<&'static str>,
}

fn sanitize_reason_for_display(
    reason: &WorkspaceUsageReason,
    workspace_authorized: bool,
    _policy: &WorkspaceUsageDisplayPolicy,
) -> WorkspaceUsageDisplayReason {
    match reason {
        WorkspaceUsageReason::ActiveSelection {
            execution_root_id,
            projection_kind,
            access_mode,
        } => WorkspaceUsageDisplayReason::ActiveSelection {
            execution_root_id: execution_root_id.clone(),
            projection_kind: *projection_kind,
            intent: access_mode.usage_intent(),
        },
        WorkspaceUsageReason::LegacyWorktreeSession { worktree_path } => {
            WorkspaceUsageDisplayReason::LegacyWorktreeSession {
                worktree_path: workspace_authorized.then(|| worktree_path.clone()),
            }
        }
        WorkspaceUsageReason::NonterminalTask {
            task_id,
            kind,
            status,
            ..
        } => WorkspaceUsageDisplayReason::NonterminalTask {
            task_id: task_id.clone(),
            kind: kind.clone(),
            status: status.clone(),
        },
        WorkspaceUsageReason::InFlightExecution {
            execution_id,
            source,
            state,
        } => WorkspaceUsageDisplayReason::InFlightExecution {
            execution_id: execution_id.clone(),
            source: *source,
            state: *state,
        },
    }
}

fn uncertainty_kind_label(uncertainty: &WorkspaceUsageUncertainty) -> &'static str {
    match uncertainty {
        WorkspaceUsageUncertainty::ExecutionExitUnknown { .. } => "execution_exit_unknown",
        WorkspaceUsageUncertainty::ExecutionAssociationUnknown { .. } => {
            "execution_association_unknown"
        }
        WorkspaceUsageUncertainty::HolderIncarnationUnknown { .. } => "holder_incarnation_unknown",
        WorkspaceUsageUncertainty::RootGenerationUnknown { .. } => "root_generation_unknown",
        WorkspaceUsageUncertainty::MalformedEvidence { .. } => "malformed_evidence",
    }
}

/// Controls how passive `agent_states` rows (rows outside
/// `idx_agent_states_workspace_usage_candidates`) are inspected:
/// - `Strict`: used by all internal safety, cleanup, handoff, deletion, and
///   reconciliation callers. Validates every `agent_states` row attached to
///   each queried `workspace_id` so even an undecodable passive `AgentState`
///   row with no open executions or holder filter fails closed with
///   `MalformedEvidence`.
/// - `Display`: used only by display-only control/UI projections (such as
///   `GET /workspace/state` across hundreds of roots). Evaluates indexed active
///   candidates plus `O(1)` primary-key lookups for active execution owners and
///   `query.holder_agent_id`, avoiding unindexed scans over historical retired
///   subagent payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsageQueryMode {
    Strict,
    Display,
}

/// Derive a consistent strict-safety snapshot usage view from `RuntimeDb` and
/// optional live execution observations.
pub(crate) fn query_workspace_usage(
    db: &RuntimeDb,
    query: &WorkspaceUsageQuery,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<WorkspaceUsageView> {
    let mut views = query_workspace_usage_batch(db, std::slice::from_ref(query), live_executions)?;
    views
        .pop()
        .context("single workspace usage query must produce one usage view")
}

/// Derive multiple targeted strict-safety workspace/root usage views inside one
/// consistent `RuntimeDb` read snapshot without repeating table scans across
/// roots (#5956).
pub(crate) fn query_workspace_usage_batch(
    db: &RuntimeDb,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Vec<WorkspaceUsageView>> {
    query_workspace_usage_batch_with_mode(db, queries, live_executions, UsageQueryMode::Strict)
}

/// Derive a single display-only usage view using the indexed active-candidate
/// fast path (#5956). Never use for cleanup, handoff, or deletion safety gates.
pub(crate) fn query_workspace_display_usage(
    db: &RuntimeDb,
    query: &WorkspaceUsageQuery,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<WorkspaceUsageView> {
    let mut views =
        query_workspace_display_usage_batch(db, std::slice::from_ref(query), live_executions)?;
    views
        .pop()
        .context("single display workspace usage query must produce one usage view")
}

/// Derive multiple display-only workspace/root usage views inside one
/// consistent `RuntimeDb` read snapshot using the indexed active-candidate fast
/// path (#5956). Never use for cleanup, handoff, or deletion safety gates.
pub(crate) fn query_workspace_display_usage_batch(
    db: &RuntimeDb,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Vec<WorkspaceUsageView>> {
    query_workspace_usage_batch_with_mode(db, queries, live_executions, UsageQueryMode::Display)
}

fn query_workspace_usage_batch_with_mode(
    db: &RuntimeDb,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
    mode: UsageQueryMode,
) -> Result<Vec<WorkspaceUsageView>> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }
    db.with_read(|connection| {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .context("begin consistent workspace usage batch snapshot transaction")?;
        query_workspace_usage_batch_on_with_mode(&tx, queries, live_executions, mode)
    })
}

/// Derive a consistent strict-safety snapshot usage view on an already-open
/// SQLite connection or transaction.
pub(crate) fn query_workspace_usage_on(
    connection: &Connection,
    query: &WorkspaceUsageQuery,
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<WorkspaceUsageView> {
    let mut views =
        query_workspace_usage_batch_on(connection, std::slice::from_ref(query), live_executions)?;
    views
        .pop()
        .context("single workspace usage query must produce one usage view")
}

/// Lazily share strict usage inputs across sequential, possibly short-circuited
/// queries. The caller must not mutate usage evidence between calls.
pub(crate) fn strict_usage_reader_tx<'a>(
    tx: &'a rusqlite::Transaction<'_>,
    live_executions: &'a [WorkspaceExecutionObservation],
) -> impl FnMut(&WorkspaceUsageQuery) -> Result<WorkspaceUsageView> + 'a {
    let mut snapshot = None;
    move |query| {
        let snapshot = match &mut snapshot {
            Some(snapshot) => snapshot,
            empty => empty.insert(PreparedUsageSnapshot::load_on(tx, live_executions)?),
        };
        let mut out = [None];
        snapshot.evaluate_workspace(
            std::slice::from_ref(query),
            &[0],
            live_executions,
            UsageQueryMode::Strict,
            &mut out,
        )?;
        out[0].take().context("missing strict workspace usage view")
    }
}

/// Derive multiple targeted strict-safety workspace/root usage views on an
/// already-open SQLite connection or transaction, loading shared candidates
/// once.
pub(crate) fn query_workspace_usage_batch_on(
    connection: &Connection,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Vec<WorkspaceUsageView>> {
    query_workspace_usage_batch_on_with_mode(
        connection,
        queries,
        live_executions,
        UsageQueryMode::Strict,
    )
}

#[cfg(test)]
pub(crate) fn query_workspace_display_usage_batch_on(
    connection: &Connection,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
) -> Result<Vec<WorkspaceUsageView>> {
    query_workspace_usage_batch_on_with_mode(
        connection,
        queries,
        live_executions,
        UsageQueryMode::Display,
    )
}

fn query_workspace_usage_batch_on_with_mode(
    connection: &Connection,
    queries: &[WorkspaceUsageQuery],
    live_executions: &[WorkspaceExecutionObservation],
    mode: UsageQueryMode,
) -> Result<Vec<WorkspaceUsageView>> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }
    let mut snapshot = PreparedUsageSnapshot::load_on(connection, live_executions)?;
    // Passive-row scope depends on the holder filter. Malformed active
    // evidence also distinguishes workspace-wide from root-targeted queries.
    let mut groups = HashMap::<_, Vec<usize>>::new();
    for (idx, query) in queries.iter().enumerate() {
        groups
            .entry((
                &query.workspace_id,
                &query.holder_agent_id,
                query.execution_root_id.is_some(),
            ))
            .or_default()
            .push(idx);
    }
    let mut out = vec![None; queries.len()];
    for indices in groups.values() {
        snapshot.evaluate_workspace(queries, indices, live_executions, mode, &mut out)?;
    }
    Ok(out
        .into_iter()
        .map(|view| view.expect("each query belongs to one workspace group"))
        .collect())
}

struct PreparedPath {
    raw: PathBuf,
    norm: PathBuf,
    norm_depth: usize,
    real: OnceCell<(PathBuf, usize)>,
}

impl PreparedPath {
    fn new(path: &Path) -> Self {
        let norm = normalize_or_raw(path);
        let norm_depth = norm.components().count();
        Self {
            raw: path.to_path_buf(),
            norm,
            norm_depth,
            real: OnceCell::new(),
        }
    }

    fn real_and_depth(&self) -> &(PathBuf, usize) {
        self.real.get_or_init(|| {
            let real = canonicalize_with_ancestor(&self.raw);
            let depth = real.components().count();
            (real, depth)
        })
    }

    fn matches_checkout(&self, root: &PreparedPath) -> bool {
        if path_is_same_or_descendant(&self.norm, &root.norm) {
            return true;
        }
        path_is_same_or_descendant(&self.real_and_depth().0, &root.real_and_depth().0)
    }
}

struct PreparedRootEntry {
    entry: ExecutionRootEntry,
    path: PreparedPath,
}

struct WorkspaceRootIndex {
    by_id: HashMap<String, usize>,
    all: Vec<PreparedRootEntry>,
    lexical: HashMap<PathBuf, Vec<usize>>,
    canonical: OnceCell<HashMap<PathBuf, Vec<usize>>>,
}

impl WorkspaceRootIndex {
    fn new(roots: Vec<ExecutionRootEntry>) -> Self {
        let mut by_id = HashMap::with_capacity(roots.len());
        let mut all = Vec::with_capacity(roots.len());
        let mut lexical = HashMap::<_, Vec<usize>>::new();
        for (idx, entry) in roots.into_iter().enumerate() {
            by_id.insert(entry.execution_root_id.clone(), idx);
            let path = PreparedPath::new(&entry.filesystem_path);
            lexical.entry(path.norm.clone()).or_default().push(idx);
            all.push(PreparedRootEntry { entry, path });
        }
        Self {
            by_id,
            all,
            lexical,
            canonical: OnceCell::new(),
        }
    }

    fn get(&self, execution_root_id: &str) -> Option<&ExecutionRootEntry> {
        self.by_id
            .get(execution_root_id)
            .map(|&idx| &self.all[idx].entry)
    }

    fn get_prepared(&self, execution_root_id: &str) -> Option<&PreparedRootEntry> {
        self.by_id.get(execution_root_id).map(|&idx| &self.all[idx])
    }

    fn root_generation(&self, execution_root_id: &str) -> Option<&str> {
        self.get(execution_root_id)
            .and_then(|entry| entry.worktree.as_ref())
            .and_then(|wt| wt.generation.as_ref())
            .map(|gen| gen.token.as_str())
    }

    // Active selections may alias *any* containing checkout, not just the
    // deepest one. A lexical match takes precedence over a canonical match
    // for the same root, even if the symlink target is deeper.
    fn matching_roots(&self, candidate: &PreparedPath) -> Vec<(usize, usize)> {
        if self.all.is_empty() {
            return Vec::new();
        }
        let canonical = self.canonical.get_or_init(|| {
            let mut paths = HashMap::<_, Vec<usize>>::new();
            for (idx, root) in self.all.iter().enumerate() {
                paths
                    .entry(root.path.real_and_depth().0.clone())
                    .or_default()
                    .push(idx);
            }
            paths
        });
        let mut matches = Vec::new();
        for path in candidate.norm.ancestors() {
            if let Some(indices) = self.lexical.get(path) {
                matches.extend(
                    indices
                        .iter()
                        .map(|&idx| (idx, self.all[idx].path.norm_depth)),
                );
            }
        }
        for path in candidate.real_and_depth().0.ancestors() {
            if let Some(indices) = canonical.get(path) {
                for &idx in indices {
                    let root = &self.all[idx].path;
                    if !path_is_same_or_descendant(&candidate.norm, &root.norm) {
                        matches.push((idx, root.real_and_depth().1));
                    }
                }
            }
        }
        matches
    }

    /// Match an absolute path against registered roots in this workspace using
    /// the most-specific path-component match. Returns all roots tied at the
    /// most-specific path (for example when a path was reused across
    /// generations). Matches both lexical normalized paths and canonicalized
    /// real paths (including symlink aliases).
    fn match_most_specific_prepared(&self, candidate: &PreparedPath) -> Vec<&ExecutionRootEntry> {
        let mut matches = self.matching_roots(candidate);
        let Some(best) = matches.iter().map(|&(_, depth)| depth).max() else {
            return Vec::new();
        };
        matches.retain(|&(_, depth)| depth == best);
        matches.sort_unstable_by_key(|&(idx, _)| idx);
        matches
            .into_iter()
            .map(|(idx, _)| &self.all[idx].entry)
            .collect()
    }

    fn match_most_specific_path(&self, raw_path: &Path) -> Vec<&ExecutionRootEntry> {
        self.match_most_specific_prepared(&PreparedPath::new(raw_path))
    }
}

pub(crate) fn normalize_or_raw(path: &Path) -> PathBuf {
    crate::system::workspace::normalize_path(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Canonicalize `path` when it exists, or canonicalize its deepest existing
/// ancestor and re-attach the normalized suffix when the leaf is absent.
/// This resolves symlink aliases consistently before and after checkout removal.
pub(crate) fn canonicalize_with_ancestor(path: &Path) -> PathBuf {
    let normalized = normalize_or_raw(path);
    if let Ok(real) = std::fs::canonicalize(&normalized) {
        return real;
    }
    let mut current = normalized.as_path();
    let mut tail = Vec::new();
    while let Some(parent) = current.parent() {
        if let Some(name) = current.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(real_parent) = std::fs::canonicalize(parent) {
            let mut resolved = real_parent;
            for part in tail.into_iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        current = parent;
    }
    normalized
}

fn path_is_same_or_descendant(candidate: &Path, root: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

/// True when `candidate` points to `root` or inside `root`, comparing both
/// lexically normalized paths and symlink-resolved real paths.
pub(crate) fn path_matches_checkout(candidate: &Path, root: &Path) -> bool {
    let cand_norm = normalize_or_raw(candidate);
    let root_norm = normalize_or_raw(root);
    if path_is_same_or_descendant(&cand_norm, &root_norm) {
        return true;
    }
    let cand_real = canonicalize_with_ancestor(candidate);
    let root_real = canonicalize_with_ancestor(root);
    path_is_same_or_descendant(&cand_real, &root_real)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HolderKey {
    agent_id: String,
    incarnation: Option<u64>,
    workspace_id: String,
    execution_root_id: Option<String>,
    root_generation: Option<String>,
}

struct HolderAccumulator {
    execution_root_path: Option<PathBuf>,
    intent: WorkspaceUsageIntent,
    reasons: BTreeSet<WorkspaceUsageReason>,
    visibility: Option<AgentVisibility>,
}

struct UsageViewBuilder {
    query: WorkspaceUsageQuery,
    holders: BTreeMap<HolderKey, HolderAccumulator>,
    uncertainties: BTreeSet<WorkspaceUsageUncertainty>,
}

impl UsageViewBuilder {
    fn new(query: WorkspaceUsageQuery) -> Self {
        Self {
            query,
            holders: BTreeMap::new(),
            uncertainties: BTreeSet::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_holder(
        &mut self,
        agent_id: String,
        incarnation: Option<u64>,
        workspace_id: String,
        execution_root_id: Option<String>,
        execution_root_path: Option<PathBuf>,
        root_generation: Option<String>,
        intent: WorkspaceUsageIntent,
        reason: WorkspaceUsageReason,
        visibility: Option<AgentVisibility>,
    ) {
        let key = HolderKey {
            agent_id,
            incarnation,
            workspace_id,
            execution_root_id,
            root_generation,
        };
        let entry = self
            .holders
            .entry(key)
            .or_insert_with(|| HolderAccumulator {
                execution_root_path: execution_root_path.clone(),
                intent,
                reasons: BTreeSet::new(),
                visibility,
            });
        entry.intent = entry.intent.merge(intent);
        if entry.execution_root_path.is_none() {
            entry.execution_root_path = execution_root_path;
        }
        if entry.visibility.is_none() {
            entry.visibility = visibility;
        }
        entry.reasons.insert(reason);
    }

    fn record_uncertainty(&mut self, uncertainty: WorkspaceUsageUncertainty) {
        self.uncertainties.insert(uncertainty);
    }

    fn finish(self) -> WorkspaceUsageView {
        let completeness = if self.uncertainties.is_empty() {
            WorkspaceUsageCompleteness::Complete
        } else {
            WorkspaceUsageCompleteness::Incomplete
        };
        let holders = self
            .holders
            .into_iter()
            .map(|(key, acc)| WorkspaceUsageHolder {
                holder: WorkspaceUsageHolderIdentity {
                    agent_id: key.agent_id,
                    incarnation: key.incarnation,
                },
                workspace_id: key.workspace_id,
                execution_root_id: key.execution_root_id,
                execution_root_path: acc.execution_root_path,
                root_generation: key.root_generation,
                intent: acc.intent,
                reasons: acc.reasons.into_iter().collect(),
                visibility: acc.visibility,
            })
            .collect();
        WorkspaceUsageView {
            query: self.query,
            completeness,
            holders,
            uncertainties: self.uncertainties.into_iter().collect(),
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
thread_local! {
    pub(crate) static WORKSPACE_ROOT_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn load_workspace_roots_on(
    connection: &Connection,
    workspace_id: &str,
) -> Result<(WorkspaceRootIndex, Vec<WorkspaceUsageUncertainty>)> {
    #[cfg(all(test, holon_lib_test_shard = "b"))]
    WORKSPACE_ROOT_LOADS.set(WORKSPACE_ROOT_LOADS.get() + 1);
    let mut stmt = connection.prepare(
        "SELECT execution_root_id, payload_json
         FROM execution_root_entries
         WHERE workspace_id = ?1
         ORDER BY created_at ASC, execution_root_id ASC",
    )?;
    let mut rows = stmt.query([workspace_id])?;
    let mut roots = Vec::new();
    let mut uncertainties = Vec::new();
    while let Some(row) = rows.next()? {
        let root_id: String = row.get(0)?;
        let payload: String = row.get(1)?;
        match holon_storage::workspace_context::decode_execution_root_entry_payload(&payload) {
            Ok(entry) => roots.push(entry),
            Err(error) => {
                uncertainties.push(WorkspaceUsageUncertainty::MalformedEvidence {
                    source: "execution_root_entries".into(),
                    record_id: root_id,
                    detail: error.to_string(),
                });
            }
        }
    }
    Ok((WorkspaceRootIndex::new(roots), uncertainties))
}

struct IdentityCache<'conn> {
    connection: &'conn Connection,
    by_id: HashMap<String, Option<Result<AgentIdentityRecord, String>>>,
}

impl<'conn> IdentityCache<'conn> {
    // Batch the primary-key lookups for active/session holders. Mark absent
    // identities as cached too, preserving the unknown-incarnation guard.
    fn preload(&mut self, ids: &HashSet<&str>) -> Result<()> {
        let missing: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| !self.by_id.contains_key(*id))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let mut stmt = self.connection.prepare(
            "SELECT agent_id, payload_json FROM agent_identities
             WHERE agent_id IN (SELECT value FROM json_each(?1))",
        )?;
        let mut rows = stmt.query([serde_json::to_string(&missing)?])?;
        while let Some(row) = rows.next()? {
            let payload: String = row.get(1)?;
            self.by_id.insert(
                row.get(0)?,
                Some(serde_json::from_str(&payload).map_err(|e| e.to_string())),
            );
        }
        for id in missing {
            self.by_id.entry(id.to_owned()).or_insert(None);
        }
        Ok(())
    }

    fn new(connection: &'conn Connection) -> Self {
        Self {
            connection,
            by_id: HashMap::new(),
        }
    }

    fn get(&mut self, agent_id: &str) -> Result<Option<&Result<AgentIdentityRecord, String>>> {
        if !self.by_id.contains_key(agent_id) {
            let raw: Option<String> = self
                .connection
                .query_row(
                    "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                    [agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            let decoded = raw.map(|payload| {
                serde_json::from_str::<AgentIdentityRecord>(&payload).map_err(|e| e.to_string())
            });
            self.by_id.insert(agent_id.to_string(), decoded);
        }
        Ok(self.by_id.get(agent_id).and_then(Option::as_ref))
    }
}

#[derive(Default)]
struct RootProjection<'a> {
    active: Vec<(&'a AgentState, &'a ActiveWorkspaceEntry, bool)>,
    sessions: Vec<(
        &'a AgentState,
        &'a PreparedPath,
        Vec<&'a ExecutionRootEntry>,
    )>,
}

struct PreparedAgentState {
    state: AgentState,
    active_exec_path: Option<PreparedPath>,
    active_cwd_path: Option<PreparedPath>,
    legacy_session_path: Option<PreparedPath>,
}

struct MalformedAgentState {
    agent_id: String,
    active_workspace_id: Option<String>,
    parsed_json: Option<Value>,
    detail: String,
}

impl MalformedAgentState {
    fn from_raw(
        agent_id: String,
        active_workspace_id: Option<String>,
        payload: &str,
        detail: String,
    ) -> Self {
        Self {
            agent_id,
            active_workspace_id,
            parsed_json: serde_json::from_str::<Value>(payload).ok(),
            detail,
        }
    }

    /// True when an `agent_states` row that failed `AgentState` deserialization
    /// cannot be proven disjoint from `query`. Checks both the SQL
    /// `active_workspace_id` column and any inspectable JSON fields so a stale
    /// or mismatched column never hides a damaged `active_workspace_entry`,
    /// `worktree_session`, or `attached_workspaces` reference.
    fn touches_query(
        &self,
        query: &WorkspaceUsageQuery,
        root_index: &WorkspaceRootIndex,
        target_root: Option<&PreparedRootEntry>,
    ) -> bool {
        if query.holder_agent_id.as_deref() == Some(self.agent_id.as_str()) {
            return true;
        }
        if self.active_workspace_id.as_deref() == Some(query.workspace_id.as_str()) {
            return true;
        }
        let Some(Value::Object(obj)) = self.parsed_json.as_ref() else {
            return self.active_workspace_id.is_none();
        };

        if let Some(active_val) = obj.get("active_workspace_entry") {
            if !active_val.is_null() {
                if query.execution_root_id.is_some() {
                    return true;
                }
                match active_val.as_object() {
                    Some(active_obj) => {
                        match active_obj.get("workspace_id").and_then(Value::as_str) {
                            Some(ws) if ws == query.workspace_id => return true,
                            None => return true,
                            Some(_other_ws) => {}
                        }
                        if active_obj
                            .get("execution_root_id")
                            .and_then(Value::as_str)
                            .is_some_and(|rid| {
                                root_index.get(rid).is_some()
                                    || rid == format!("canonical_root:{}", query.workspace_id)
                            })
                        {
                            return true;
                        }
                        for path_field in ["execution_root", "cwd"] {
                            if let Some(raw_path) =
                                active_obj.get(path_field).and_then(Value::as_str)
                            {
                                let path = Path::new(raw_path);
                                if !root_index.match_most_specific_path(path).is_empty()
                                    || target_root.is_some_and(|target| {
                                        path_matches_checkout(path, &target.entry.filesystem_path)
                                    })
                                {
                                    return true;
                                }
                            }
                        }
                    }
                    None => return true,
                }
            }
        }

        if obj.get("worktree_session").is_some_and(|v| !v.is_null()) {
            return true;
        }

        if let Some(attached_val) = obj.get("attached_workspaces") {
            if !attached_val.is_null() {
                match attached_val.as_array() {
                    Some(items) => {
                        if items
                            .iter()
                            .any(|item| item.as_str().is_none_or(|ws| ws == query.workspace_id))
                        {
                            return true;
                        }
                    }
                    None => return true,
                }
            }
        }

        false
    }
}

enum CachedPassiveAgentState {
    Valid(Box<AgentState>),
    Malformed(MalformedAgentState),
}

impl CachedPassiveAgentState {
    fn from_raw(agent_id: String, active_workspace_id: Option<String>, payload: &str) -> Self {
        match serde_json::from_str::<AgentState>(payload) {
            Ok(state) => Self::Valid(Box::new(state)),
            Err(error) => Self::Malformed(MalformedAgentState::from_raw(
                agent_id,
                active_workspace_id,
                payload,
                error.to_string(),
            )),
        }
    }
}

struct LoadedValidTask {
    task_id: String,
    owner_agent_id: String,
    child_agent_id: Option<String>,
    column_incarnation: Option<i64>,
    status_col: String,
    task: TaskRecord,
    path_candidates: Vec<PreparedPath>,
}

enum LoadedTaskRow {
    Valid(Box<LoadedValidTask>),
    Malformed { task_id: String, detail: String },
}

enum LoadedToolRow {
    Pending {
        evidence_id: String,
        agent_id: String,
        explicit_incarnation: Option<u64>,
        explicit_workdir: Option<PreparedPath>,
    },
    Malformed {
        evidence_id: String,
        agent_id: String,
        detail: String,
    },
}

/// Shared active-candidate snapshot evaluated across one or many
/// `WorkspaceUsageQuery` entries inside the same SQLite read transaction (#5956).
struct PreparedUsageSnapshot<'conn> {
    connection: &'conn Connection,
    workspace_roots: HashMap<String, (WorkspaceRootIndex, Vec<WorkspaceUsageUncertainty>)>,
    candidate_states: Vec<PreparedAgentState>,
    candidate_ids: HashSet<String>,
    malformed_states: Vec<MalformedAgentState>,
    malformed_ids: HashSet<String>,
    referenced_execution_agents: Vec<String>,
    passive_states: HashMap<String, Option<CachedPassiveAgentState>>,
    strict_workspace_passive_ids: HashMap<String, Vec<String>>,
    nonterminal_tasks: Vec<LoadedTaskRow>,
    nonterminal_turns: Vec<(String, String, Option<u64>)>,
    open_attempts: Vec<(String, String, Option<u64>)>,
    pending_or_invalid_tools: Vec<LoadedToolRow>,
    identities: IdentityCache<'conn>,
    registered_root_workspaces: HashMap<String, Option<String>>,
}

impl<'conn> PreparedUsageSnapshot<'conn> {
    fn load_on(
        connection: &'conn Connection,
        live_executions: &[WorkspaceExecutionObservation],
    ) -> Result<Self> {
        // 1. Load active/session/run/column-bound/malformed `agent_states`
        //    candidates via `idx_agent_states_workspace_usage_candidates`.
        let mut candidate_states = Vec::new();
        let mut candidate_ids = HashSet::new();
        let mut malformed_states = Vec::new();
        let mut malformed_ids = HashSet::new();
        {
            let mut stmt = connection.prepare(ACTIVE_OR_INVALID_AGENT_STATES_SQL)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let agent_id: String = row.get(0)?;
                let active_workspace_id: Option<String> = row.get(1)?;
                let payload: String = row.get(2)?;
                match serde_json::from_str::<AgentState>(&payload) {
                    Ok(state) => {
                        let active_exec_path = state
                            .active_workspace_entry
                            .as_ref()
                            .map(|entry| PreparedPath::new(&entry.execution_root));
                        let active_cwd_path = state
                            .active_workspace_entry
                            .as_ref()
                            .map(|entry| PreparedPath::new(&entry.cwd));
                        let legacy_session_path = state
                            .worktree_session
                            .as_ref()
                            .map(|session| PreparedPath::new(&session.worktree_path));
                        candidate_ids.insert(state.id.clone());
                        candidate_ids.insert(agent_id);
                        candidate_states.push(PreparedAgentState {
                            state,
                            active_exec_path,
                            active_cwd_path,
                            legacy_session_path,
                        });
                    }
                    Err(error) => {
                        malformed_ids.insert(agent_id.clone());
                        malformed_states.push(MalformedAgentState::from_raw(
                            agent_id,
                            active_workspace_id,
                            &payload,
                            error.to_string(),
                        ));
                    }
                }
            }
        }

        // 2. Load nonterminal tasks once via `idx_tasks_nonterminal`.
        let mut nonterminal_tasks = Vec::new();
        {
            let mut stmt = connection.prepare(NONTERMINAL_TASKS_SQL)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let task_id: String = row.get(0)?;
                let owner_agent_id: String = row.get(1)?;
                let child_agent_id: Option<String> = row.get(2)?;
                let column_incarnation: Option<i64> = row.get(3)?;
                let status_col: String = row.get(4)?;
                let payload: String = row.get(5)?;
                match serde_json::from_str::<TaskRecord>(&payload) {
                    Ok(task) => {
                        if is_terminal_task_status(&task.status) {
                            continue;
                        }
                        let mut path_candidates = Vec::new();
                        if let Some(detail) = task.detail.as_ref() {
                            let mut raw_paths = Vec::new();
                            if let Some(p) = detail
                                .pointer("/worktree/worktree_path")
                                .and_then(Value::as_str)
                            {
                                raw_paths.push(p);
                            }
                            if let Some(p) = detail.get("workdir").and_then(Value::as_str) {
                                if !raw_paths.contains(&p) {
                                    raw_paths.push(p);
                                }
                            }
                            for p in raw_paths {
                                path_candidates.push(PreparedPath::new(Path::new(p)));
                            }
                        }
                        nonterminal_tasks.push(LoadedTaskRow::Valid(Box::new(LoadedValidTask {
                            task_id,
                            owner_agent_id,
                            child_agent_id,
                            column_incarnation,
                            status_col,
                            task,
                            path_candidates,
                        })));
                    }
                    Err(error) => {
                        nonterminal_tasks.push(LoadedTaskRow::Malformed {
                            task_id,
                            detail: error.to_string(),
                        });
                    }
                }
            }
        }

        // 3. Load non-terminal turns once via `idx_turn_records_nonterminal`.
        let mut nonterminal_turns = Vec::new();
        {
            let mut stmt = connection.prepare(NONTERMINAL_TURNS_SQL)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let turn_id: String = row.get(0)?;
                let agent_id: String = row.get(1)?;
                let incarnation: Option<u64> = row
                    .get::<_, Option<i64>>(2)?
                    .and_then(|v| u64::try_from(v).ok());
                nonterminal_turns.push((turn_id, agent_id, incarnation));
            }
        }

        // 4. Load open execution protocol attempts once via `execution_protocol_one_open_attempt`.
        let mut open_attempts = Vec::new();
        {
            let mut stmt = connection.prepare(OPEN_EXECUTION_ATTEMPTS_SQL)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let attempt_id: String = row.get(0)?;
                let agent_id: String = row.get(1)?;
                let incarnation: Option<u64> = row
                    .get::<_, Option<i64>>(2)?
                    .and_then(|v| u64::try_from(v).ok());
                open_attempts.push((attempt_id, agent_id, incarnation));
            }
        }

        // 5. Load pending or invalid tool executions once via `idx_tool_executions_pending_candidates`.
        let mut pending_or_invalid_tools = Vec::new();
        {
            let mut stmt = connection.prepare(PENDING_OR_INVALID_TOOL_EXECUTIONS_SQL)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let evidence_id: String = row.get(0)?;
                let agent_id: String = row.get(1)?;
                let payload_str: String = row.get(2)?;
                match serde_json::from_str::<Value>(&payload_str) {
                    Ok(payload) => {
                        if payload.get("status").and_then(Value::as_str) != Some("pending") {
                            continue;
                        }
                        let explicit_incarnation = payload
                            .pointer("/call_binding/incarnation")
                            .and_then(Value::as_u64);
                        let explicit_workdir = payload
                            .pointer("/input/workdir")
                            .and_then(Value::as_str)
                            .or_else(|| payload.pointer("/input/cwd").and_then(Value::as_str))
                            .or_else(|| payload.pointer("/input/path").and_then(Value::as_str))
                            .map(|w| PreparedPath::new(Path::new(w)));
                        pending_or_invalid_tools.push(LoadedToolRow::Pending {
                            evidence_id,
                            agent_id,
                            explicit_incarnation,
                            explicit_workdir,
                        });
                    }
                    Err(error) => {
                        pending_or_invalid_tools.push(LoadedToolRow::Malformed {
                            evidence_id,
                            agent_id,
                            detail: error.to_string(),
                        });
                    }
                }
            }
        }

        let mut snapshot = Self {
            connection,
            workspace_roots: HashMap::new(),
            candidate_states,
            candidate_ids,
            malformed_states,
            malformed_ids,
            referenced_execution_agents: Vec::new(),
            passive_states: HashMap::new(),
            strict_workspace_passive_ids: HashMap::new(),
            nonterminal_tasks,
            nonterminal_turns,
            open_attempts,
            pending_or_invalid_tools,
            identities: IdentityCache::new(connection),
            registered_root_workspaces: HashMap::new(),
        };

        // Pre-resolve passive `agent_states` rows by primary key ONLY for
        // agents that currently own an open turn, open attempt, pending/corrupt
        // tool execution, or live execution observation.
        let mut referenced_passive_set = BTreeSet::new();
        for (_, agent_id, _) in &snapshot.nonterminal_turns {
            if !snapshot.candidate_ids.contains(agent_id)
                && !snapshot.malformed_ids.contains(agent_id)
            {
                referenced_passive_set.insert(agent_id.clone());
            }
        }
        for (_, agent_id, _) in &snapshot.open_attempts {
            if !snapshot.candidate_ids.contains(agent_id)
                && !snapshot.malformed_ids.contains(agent_id)
            {
                referenced_passive_set.insert(agent_id.clone());
            }
        }
        for tool in &snapshot.pending_or_invalid_tools {
            let agent_id = match tool {
                LoadedToolRow::Pending { agent_id, .. }
                | LoadedToolRow::Malformed { agent_id, .. } => agent_id,
            };
            if !snapshot.candidate_ids.contains(agent_id)
                && !snapshot.malformed_ids.contains(agent_id)
            {
                referenced_passive_set.insert(agent_id.clone());
            }
        }
        for obs in live_executions {
            if obs.state != WorkspaceExecutionState::Exited
                && !snapshot.candidate_ids.contains(&obs.holder_agent_id)
                && !snapshot.malformed_ids.contains(&obs.holder_agent_id)
            {
                referenced_passive_set.insert(obs.holder_agent_id.clone());
            }
        }
        let referenced_execution_agents: Vec<String> = referenced_passive_set.into_iter().collect();
        for agent_id in &referenced_execution_agents {
            snapshot.ensure_passive_agent_loaded(agent_id)?;
        }
        snapshot.referenced_execution_agents = referenced_execution_agents;

        Ok(snapshot)
    }

    fn ensure_workspace_roots_loaded(&mut self, workspace_id: &str) -> Result<()> {
        if !self.workspace_roots.contains_key(workspace_id) {
            let loaded = load_workspace_roots_on(self.connection, workspace_id)?;
            self.workspace_roots
                .insert(workspace_id.to_string(), loaded);
        }
        Ok(())
    }

    fn ensure_passive_agent_loaded(&mut self, agent_id: &str) -> Result<()> {
        if self.candidate_ids.contains(agent_id)
            || self.malformed_ids.contains(agent_id)
            || self.passive_states.contains_key(agent_id)
        {
            return Ok(());
        }
        let raw: Option<(Option<String>, String)> = self
            .connection
            .query_row(
                "SELECT active_workspace_id, payload_json FROM agent_states WHERE agent_id = ?1",
                [agent_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let decoded = raw.map(|(active_workspace_id, payload)| {
            CachedPassiveAgentState::from_raw(agent_id.to_string(), active_workspace_id, &payload)
        });
        self.passive_states.insert(agent_id.to_string(), decoded);
        Ok(())
    }

    /// In `Strict` safety mode, load and decode every passive `agent_states`
    /// row whose `attached_workspaces` references `workspace_id` (or has
    /// non-array / non-string corruption in `attached_workspaces`) once per
    /// distinct `workspace_id` in the snapshot.
    fn ensure_strict_workspace_passive_loaded(&mut self, workspace_id: &str) -> Result<()> {
        if self.strict_workspace_passive_ids.contains_key(workspace_id) {
            return Ok(());
        }
        let mut stmt = self
            .connection
            .prepare(STRICT_WORKSPACE_PASSIVE_AGENT_STATES_SQL)?;
        let mut rows = stmt.query([workspace_id])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            let agent_id: String = row.get(0)?;
            let active_workspace_id: Option<String> = row.get(1)?;
            let payload: String = row.get(2)?;
            if self.candidate_ids.contains(&agent_id) || self.malformed_ids.contains(&agent_id) {
                continue;
            }
            if !self.passive_states.contains_key(&agent_id) {
                let cached = CachedPassiveAgentState::from_raw(
                    agent_id.clone(),
                    active_workspace_id,
                    &payload,
                );
                self.passive_states.insert(agent_id.clone(), Some(cached));
            }
            ids.push(agent_id);
        }
        self.strict_workspace_passive_ids
            .insert(workspace_id.to_string(), ids);
        Ok(())
    }

    fn evaluate_workspace(
        &mut self,
        queries: &[WorkspaceUsageQuery],
        indices: &[usize],
        live_executions: &[WorkspaceExecutionObservation],
        mode: UsageQueryMode,
        out: &mut [Option<WorkspaceUsageView>],
    ) -> Result<()> {
        let query = &queries[indices[0]];
        self.ensure_workspace_roots_loaded(&query.workspace_id)?;
        if let Some(holder_id) = query.holder_agent_id.as_deref() {
            self.ensure_passive_agent_loaded(holder_id)?;
        }
        if mode == UsageQueryMode::Strict {
            self.ensure_strict_workspace_passive_loaded(&query.workspace_id)?;
        }

        let Self {
            connection,
            workspace_roots,
            candidate_states,
            candidate_ids,
            malformed_states,
            malformed_ids,
            referenced_execution_agents,
            passive_states,
            strict_workspace_passive_ids,
            nonterminal_tasks,
            nonterminal_turns,
            open_attempts,
            pending_or_invalid_tools,
            identities,
            registered_root_workspaces,
        } = self;

        let (root_index, root_uncertainties) = workspace_roots
            .get(&query.workspace_id)
            .expect("workspace roots loaded");
        let target_root = query
            .execution_root_id
            .as_deref()
            .and_then(|id| root_index.get_prepared(id));
        let mut uncertainties = root_uncertainties.clone();
        for malformed in malformed_states.iter() {
            if malformed.touches_query(query, root_index, target_root) {
                uncertainties.push(WorkspaceUsageUncertainty::MalformedEvidence {
                    source: "agent_states".into(),
                    record_id: malformed.agent_id.clone(),
                    detail: malformed.detail.clone(),
                });
            }
        }

        let mut attached_agents = HashSet::new();
        let mut active_by_agent = HashMap::new();
        let mut legacy_agents = HashSet::new();
        let mut runs = Vec::new();
        let mut holder_ids = HashSet::new();
        let mut projections = HashMap::new();
        for &idx in indices {
            projections
                .entry(queries[idx].execution_root_id.as_deref())
                .or_insert_with(RootProjection::default);
        }
        for candidate in candidate_states.iter() {
            let state = &candidate.state;
            if state.attached_workspaces.contains(&query.workspace_id) {
                attached_agents.insert(state.id.clone());
            }
            if let Some(active) = &state.active_workspace_entry {
                if active.workspace_id == query.workspace_id {
                    active_by_agent.insert(state.id.clone(), active.clone());
                }
                let mut targets = Vec::new();
                if query.execution_root_id.is_some() {
                    targets.push(Some(active.execution_root_id.as_str()));
                    for path in candidate
                        .active_exec_path
                        .iter()
                        .chain(candidate.active_cwd_path.iter())
                    {
                        for (idx, _) in root_index.matching_roots(path) {
                            targets
                                .push(Some(root_index.all[idx].entry.execution_root_id.as_str()));
                        }
                    }
                    targets.sort_unstable();
                    targets.dedup();
                } else {
                    targets.push(None);
                }
                for target in targets {
                    let alias = target.is_some_and(|id| id != active.execution_root_id);
                    if !alias && active.workspace_id != query.workspace_id {
                        continue;
                    }
                    if let Some(projection) = projections.get_mut(&target) {
                        projection.active.push((state, active, alias));
                        holder_ids.insert(state.id.as_str());
                    }
                }
            }
            if let Some(path) = &candidate.legacy_session_path {
                let matched = root_index.match_most_specific_prepared(path);
                if !matched.is_empty() {
                    legacy_agents.insert(state.id.clone());
                    if let Some(projection) = projections.get_mut(&None) {
                        projection.sessions.push((state, path, matched));
                        holder_ids.insert(state.id.as_str());
                    } else {
                        for root in matched {
                            if let Some(projection) =
                                projections.get_mut(&Some(root.execution_root_id.as_str()))
                            {
                                projection.sessions.push((state, path, vec![root]));
                                holder_ids.insert(state.id.as_str());
                            }
                        }
                    }
                }
            }
            if let Some(run_id) = state.current_run_id.as_deref() {
                runs.push((state.id.as_str(), run_id));
            }
        }
        if indices.len() > 1 {
            identities.preload(&holder_ids)?;
        }

        // Consult ONLY the passive `agent_states` rows applicable to THIS
        // specific query (`referenced_execution_agents`, `query.holder_agent_id`,
        // and—in `Strict` mode—passive rows attached to `query.workspace_id`),
        // never iterating unrelated cache entries populated by sibling queries
        // in the same batch.
        let mut query_passive_ids = BTreeSet::<&str>::new();
        for agent_id in referenced_execution_agents.iter() {
            query_passive_ids.insert(agent_id.as_str());
        }
        if let Some(holder_id) = query.holder_agent_id.as_deref() {
            if !candidate_ids.contains(holder_id) && !malformed_ids.contains(holder_id) {
                query_passive_ids.insert(holder_id);
            }
        }
        if mode == UsageQueryMode::Strict {
            if let Some(ws_ids) = strict_workspace_passive_ids.get(&query.workspace_id) {
                for agent_id in ws_ids {
                    query_passive_ids.insert(agent_id.as_str());
                }
            }
        }
        for agent_id in query_passive_ids {
            match passive_states.get(agent_id).and_then(Option::as_ref) {
                Some(CachedPassiveAgentState::Valid(state)) => {
                    if state
                        .attached_workspaces
                        .iter()
                        .any(|ws| ws == &query.workspace_id)
                    {
                        attached_agents.insert(state.id.clone());
                    }
                }
                Some(CachedPassiveAgentState::Malformed(malformed)) => {
                    if malformed.touches_query(query, root_index, target_root) {
                        uncertainties.push(WorkspaceUsageUncertainty::MalformedEvidence {
                            source: "agent_states".into(),
                            record_id: malformed.agent_id.clone(),
                            detail: malformed.detail.clone(),
                        });
                    }
                }
                None => {}
            }
        }

        for &idx in indices {
            let query = &queries[idx];
            let mut builder = UsageViewBuilder::new(query.clone());
            builder.uncertainties.extend(uncertainties.iter().cloned());
            let projection = &projections[&query.execution_root_id.as_deref()];
            for &(state, active, alias) in &projection.active {
                collect_active_selection(
                    state,
                    active,
                    alias,
                    root_index,
                    identities,
                    query,
                    &mut builder,
                )?;
            }
            for (state, path, targets) in &projection.sessions {
                collect_legacy_worktree_session(
                    state,
                    path,
                    targets,
                    identities,
                    query,
                    &mut builder,
                )?;
            }
            for &(agent_id, run_id) in &runs {
                collect_durable_agent_execution(
                    agent_id,
                    None,
                    run_id,
                    WorkspaceExecutionSource::DurableRun,
                    &active_by_agent,
                    &attached_agents,
                    &legacy_agents,
                    root_index,
                    identities,
                    query,
                    live_executions,
                    &mut builder,
                )?;
            }

            // Source 2: Nonterminal tasks (`queued`, `running`, `cancelling`).
            collect_nonterminal_tasks(
                nonterminal_tasks,
                root_index,
                identities,
                query,
                &mut builder,
            )?;

            // Source 3B: Durable non-terminal turns, open execution attempts, and
            // pending tool executions.
            collect_durable_executions(
                nonterminal_turns,
                open_attempts,
                pending_or_invalid_tools,
                &active_by_agent,
                &attached_agents,
                &legacy_agents,
                root_index,
                identities,
                query,
                live_executions,
                &mut builder,
            )?;

            // Source 3C: Live runtime execution observations.
            for observation in live_executions {
                collect_live_execution_observation(
                    connection,
                    registered_root_workspaces,
                    observation,
                    &attached_agents,
                    root_index,
                    identities,
                    query,
                    &mut builder,
                )?;
            }

            out[idx] = Some(builder.finish());
        }
        Ok(())
    }
}

fn resolve_holder_incarnation(
    agent_id: &str,
    explicit_incarnation: Option<u64>,
    identities: &mut IdentityCache<'_>,
    source: &str,
    record_id: &str,
    builder: &mut UsageViewBuilder,
) -> Result<(Option<u64>, Option<AgentVisibility>)> {
    let identity = match identities.get(agent_id)? {
        Some(Ok(record)) => Some(record),
        Some(Err(detail)) => {
            builder.record_uncertainty(WorkspaceUsageUncertainty::MalformedEvidence {
                source: "agent_identities".into(),
                record_id: agent_id.to_string(),
                detail: detail.clone(),
            });
            None
        }
        None => None,
    };
    let visibility = identity.map(|record| record.visibility);
    if let Some(inc) = explicit_incarnation {
        return Ok((Some(inc), visibility));
    }
    if let Some(identity) = identity {
        if source == "agent_states" {
            // `agent_states` holds the current incarnation's durable state.
            return Ok((Some(identity.incarnation), visibility));
        }
        if identity.incarnation == 1 && identity.status != AgentRegistryStatus::Deleted {
            return Ok((Some(1), visibility));
        }
    }
    builder.record_uncertainty(WorkspaceUsageUncertainty::HolderIncarnationUnknown {
        holder_agent_id: agent_id.to_string(),
        source: source.to_string(),
        record_id: record_id.to_string(),
    });
    Ok((None, visibility))
}

fn matches_holder_filter(
    query: &WorkspaceUsageQuery,
    agent_id: &str,
    incarnation: Option<u64>,
    source: &str,
    record_id: &str,
    builder: &mut UsageViewBuilder,
) -> bool {
    if let Some(expected_agent) = query.holder_agent_id.as_deref() {
        if agent_id != expected_agent {
            return false;
        }
    }
    if let Some(expected_incarnation) = query.holder_incarnation {
        match incarnation {
            Some(actual) => return actual == expected_incarnation,
            None => {
                builder.record_uncertainty(WorkspaceUsageUncertainty::HolderIncarnationUnknown {
                    holder_agent_id: agent_id.to_string(),
                    source: source.to_string(),
                    record_id: record_id.to_string(),
                });
                return false;
            }
        }
    }
    true
}

fn matches_root_generation(
    query: &WorkspaceUsageQuery,
    actual_generation: Option<&str>,
    execution_root_id: Option<&str>,
    source: &str,
    record_id: &str,
    builder: &mut UsageViewBuilder,
) -> bool {
    let Some(expected_generation) = query.root_generation.as_deref() else {
        return true;
    };
    match actual_generation {
        Some(actual) => actual == expected_generation,
        None => {
            // Unproven generation cannot be proven to belong to a different
            // generation; retain protection and mark incomplete.
            builder.record_uncertainty(WorkspaceUsageUncertainty::RootGenerationUnknown {
                execution_root_id: execution_root_id.map(str::to_owned),
                source: source.to_string(),
                record_id: record_id.to_string(),
            });
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_active_selection(
    state: &AgentState,
    active: &ActiveWorkspaceEntry,
    matched_by_alias_path: bool,
    root_index: &WorkspaceRootIndex,
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    let root_generation = if matched_by_alias_path {
        None
    } else {
        root_index
            .root_generation(&active.execution_root_id)
            .map(str::to_owned)
    };
    if !matches_root_generation(
        query,
        root_generation.as_deref(),
        Some(&active.execution_root_id),
        "agent_states",
        &state.id,
        builder,
    ) {
        return Ok(());
    }
    let (incarnation, visibility) = resolve_holder_incarnation(
        &state.id,
        None,
        identities,
        "agent_states",
        &state.id,
        builder,
    )?;
    if !matches_holder_filter(
        query,
        &state.id,
        incarnation,
        "agent_states",
        &state.id,
        builder,
    ) {
        return Ok(());
    }
    builder.record_holder(
        state.id.clone(),
        incarnation,
        active.workspace_id.clone(),
        Some(active.execution_root_id.clone()),
        Some(active.execution_root.clone()),
        root_generation,
        active.access_mode.usage_intent(),
        WorkspaceUsageReason::ActiveSelection {
            execution_root_id: active.execution_root_id.clone(),
            projection_kind: active.projection_kind,
            access_mode: active.access_mode,
        },
        visibility,
    );
    Ok(())
}

fn collect_legacy_worktree_session(
    state: &AgentState,
    worktree_path: &PreparedPath,
    targets: &[&ExecutionRootEntry],
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    let (incarnation, visibility) = resolve_holder_incarnation(
        &state.id,
        None,
        identities,
        "agent_states",
        &state.id,
        builder,
    )?;
    if !matches_holder_filter(
        query,
        &state.id,
        incarnation,
        "agent_states",
        &state.id,
        builder,
    ) {
        return Ok(());
    }
    let ambiguous = targets.len() > 1;
    for root in targets {
        // Skip duplicating if `active_workspace_entry` already points to a
        // different registered root id at a different path; when it points to
        // this exact root, coalesce the legacy session reason cleanly.
        let generation = root
            .worktree
            .as_ref()
            .and_then(|wt| wt.generation.as_ref())
            .map(|gen| gen.token.as_str());
        if ambiguous || query.root_generation.is_some() {
            // A legacy path-only session has no generation proof.
            builder.record_uncertainty(WorkspaceUsageUncertainty::RootGenerationUnknown {
                execution_root_id: Some(root.execution_root_id.clone()),
                source: "worktree_session".into(),
                record_id: state.id.clone(),
            });
        }
        builder.record_holder(
            state.id.clone(),
            incarnation,
            query.workspace_id.clone(),
            Some(root.execution_root_id.clone()),
            Some(root.filesystem_path.clone()),
            generation.map(str::to_owned),
            WorkspaceUsageIntent::Write,
            WorkspaceUsageReason::LegacyWorktreeSession {
                worktree_path: worktree_path.raw.clone(),
            },
            visibility,
        );
    }
    Ok(())
}

struct TaskRootBinding {
    execution_root_id: Option<String>,
    execution_root_path: Option<PathBuf>,
    root_generation: Option<String>,
    intent: WorkspaceUsageIntent,
    generation_unproven: bool,
}

pub(super) const ACTIVE_OR_INVALID_AGENT_STATES_SQL: &str = "
SELECT agent_id, active_workspace_id, payload_json
FROM agent_states
WHERE active_workspace_id IS NOT NULL
   OR current_run_id IS NOT NULL
   OR CASE
        WHEN json_valid(payload_json) THEN
          json_type(payload_json) != 'object'
          OR json_extract(payload_json, '$.active_workspace_entry') IS NOT NULL
          OR json_extract(payload_json, '$.worktree_session') IS NOT NULL
          OR json_extract(payload_json, '$.current_run_id') IS NOT NULL
        ELSE 1
      END
ORDER BY agent_id ASC";

const STRICT_WORKSPACE_PASSIVE_AGENT_STATES_SQL: &str = "
SELECT agent_id, active_workspace_id, payload_json
FROM agent_states
WHERE active_workspace_id IS NULL
  AND current_run_id IS NULL
  AND CASE
        WHEN json_valid(payload_json) THEN
          CASE
            WHEN json_type(payload_json) = 'object'
             AND json_extract(payload_json, '$.active_workspace_entry') IS NULL
             AND json_extract(payload_json, '$.worktree_session') IS NULL
             AND json_extract(payload_json, '$.current_run_id') IS NULL
            THEN (
                (
                    json_extract(payload_json, '$.attached_workspaces') IS NOT NULL
                    AND json_type(payload_json, '$.attached_workspaces') != 'array'
                )
                OR EXISTS (
                    SELECT 1
                    FROM json_each(
                        CASE
                            WHEN json_valid(payload_json)
                             AND json_type(payload_json, '$.attached_workspaces') = 'array'
                            THEN json_extract(payload_json, '$.attached_workspaces')
                            ELSE '[]'
                        END
                    ) a
                    WHERE a.value = ?1 OR a.type != 'text'
                )
            )
            ELSE 0
          END
        ELSE 0
      END
ORDER BY agent_id ASC";

pub(super) const NONTERMINAL_TASKS_SQL: &str = "
SELECT task_id, owner_agent_id, child_agent_id, identity_incarnation, status, payload_json
FROM tasks
WHERE status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')
ORDER BY task_id ASC";

pub(super) const NONTERMINAL_TURNS_SQL: &str = "
SELECT turn_id, agent_id, identity_incarnation
FROM turn_records
WHERE terminal_kind IS NULL
ORDER BY turn_id ASC";

pub(super) const OPEN_EXECUTION_ATTEMPTS_SQL: &str = "
SELECT attempt_id, agent_id, identity_incarnation
FROM execution_protocol_attempts
WHERE lifecycle_state = 'open'
ORDER BY agent_id ASC, attempt_id ASC";

pub(super) const PENDING_OR_INVALID_TOOL_EXECUTIONS_SQL: &str = "
SELECT evidence_id, agent_id, payload_json
FROM tool_executions
WHERE CASE WHEN json_valid(payload_json)
      THEN json_extract(payload_json, '$.status') = 'pending'
      ELSE 1 END
ORDER BY evidence_id ASC";

fn collect_nonterminal_tasks(
    nonterminal_tasks: &[LoadedTaskRow],
    root_index: &WorkspaceRootIndex,
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    for loaded in nonterminal_tasks {
        let valid = match loaded {
            LoadedTaskRow::Valid(valid) => valid.as_ref(),
            LoadedTaskRow::Malformed { task_id, detail } => {
                builder.record_uncertainty(WorkspaceUsageUncertainty::MalformedEvidence {
                    source: "tasks".into(),
                    record_id: task_id.clone(),
                    detail: detail.clone(),
                });
                continue;
            }
        };
        let bindings =
            resolve_task_root_bindings(&valid.task, &valid.path_candidates, root_index, query);
        if bindings.is_empty() {
            continue;
        }

        let explicit_incarnation = valid
            .column_incarnation
            .and_then(|value| u64::try_from(value).ok())
            .or_else(|| task_detail_parent_incarnation(&valid.task));
        let (incarnation, visibility) = resolve_holder_incarnation(
            &valid.owner_agent_id,
            explicit_incarnation,
            identities,
            "tasks",
            &valid.task_id,
            builder,
        )?;
        if !matches_holder_filter(
            query,
            &valid.owner_agent_id,
            incarnation,
            "tasks",
            &valid.task_id,
            builder,
        ) {
            continue;
        }

        let task_child_id = valid.child_agent_id.clone().or_else(|| {
            valid
                .task
                .detail
                .as_ref()
                .and_then(|detail| detail.get("child_agent_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        let status_str = task_status_label(&valid.task.status, &valid.status_col);
        for binding in bindings {
            if binding.generation_unproven && query.root_generation.is_some() {
                builder.record_uncertainty(WorkspaceUsageUncertainty::RootGenerationUnknown {
                    execution_root_id: binding.execution_root_id.clone(),
                    source: "tasks".into(),
                    record_id: valid.task_id.clone(),
                });
            }
            if !binding.generation_unproven
                && !matches_root_generation(
                    query,
                    binding.root_generation.as_deref(),
                    binding.execution_root_id.as_deref(),
                    "tasks",
                    &valid.task_id,
                    builder,
                )
            {
                continue;
            }
            builder.record_holder(
                valid.owner_agent_id.clone(),
                incarnation,
                query.workspace_id.clone(),
                binding.execution_root_id,
                binding.execution_root_path,
                binding.root_generation,
                binding.intent,
                WorkspaceUsageReason::NonterminalTask {
                    task_id: valid.task_id.clone(),
                    kind: valid.task.kind.as_str().to_string(),
                    status: status_str.clone(),
                    child_agent_id: task_child_id.clone(),
                },
                visibility,
            );
        }
    }
    Ok(())
}

fn task_detail_parent_incarnation(task: &TaskRecord) -> Option<u64> {
    let detail = task.detail.as_ref()?;
    detail
        .pointer("/worktree/registration/parent_incarnation")
        .and_then(Value::as_u64)
        .or_else(|| detail.get("owner_incarnation").and_then(Value::as_u64))
}

fn task_status_label(status: &TaskStatus, fallback: &str) -> String {
    let label = match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Running => "running",
        TaskStatus::Cancelling => "cancelling",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        TaskStatus::Interrupted => "interrupted",
    };
    if label.is_empty() {
        fallback.to_string()
    } else {
        label.to_string()
    }
}

fn task_intent(task: &TaskRecord) -> WorkspaceUsageIntent {
    if let Some(mode) = task
        .detail
        .as_ref()
        .and_then(|detail| detail.get("access_mode"))
        .and_then(|value| serde_json::from_value::<WorkspaceAccessMode>(value.clone()).ok())
    {
        return mode.usage_intent();
    }
    match task.kind {
        TaskKind::CommandTask | TaskKind::WorktreeSubagentTask => WorkspaceUsageIntent::Write,
        _ => WorkspaceUsageIntent::Read,
    }
}

fn resolve_task_root_bindings(
    task: &TaskRecord,
    path_candidates: &[PreparedPath],
    root_index: &WorkspaceRootIndex,
    query: &WorkspaceUsageQuery,
) -> Vec<TaskRootBinding> {
    let Some(detail) = task.detail.as_ref() else {
        return Vec::new();
    };
    let intent = task_intent(task);

    // Priority 1: Explicit worktree registration or execution_root_id on task detail.
    let explicit_root_id = detail
        .pointer("/worktree/registration/execution_root_id")
        .and_then(Value::as_str)
        .or_else(|| detail.get("execution_root_id").and_then(Value::as_str));
    let explicit_workspace_id = detail
        .pointer("/worktree/registration/workspace_id")
        .and_then(Value::as_str)
        .or_else(|| detail.get("workspace_id").and_then(Value::as_str));
    let explicit_generation = detail
        .pointer("/worktree/registration/generation_token")
        .and_then(Value::as_str)
        .or_else(|| detail.get("root_generation").and_then(Value::as_str))
        .map(str::to_owned);

    if let Some(root_id) = explicit_root_id {
        let registered = root_index.get(root_id);
        let belongs_to_workspace = registered.is_some()
            || explicit_workspace_id == Some(query.workspace_id.as_str())
            || root_id == format!("canonical_root:{}", query.workspace_id);
        let matches_expected_root = query
            .execution_root_id
            .as_deref()
            .is_none_or(|expected| expected == root_id);
        if belongs_to_workspace && matches_expected_root {
            let path = registered
                .map(|entry| entry.filesystem_path.clone())
                .or_else(|| {
                    detail
                        .pointer("/worktree/worktree_path")
                        .and_then(Value::as_str)
                        .or_else(|| detail.get("workdir").and_then(Value::as_str))
                        .map(PathBuf::from)
                });
            let resolved_generation = explicit_generation
                .or_else(|| root_index.root_generation(root_id).map(str::to_owned));
            let generation_unproven = resolved_generation.is_none();
            return vec![TaskRootBinding {
                execution_root_id: Some(root_id.to_string()),
                execution_root_path: path,
                root_generation: resolved_generation,
                intent,
                generation_unproven,
            }];
        }
        // Even if `explicit_root_id` points to a different/stale root ID, fall
        // through to check whether the task's checkout paths alias the queried
        // checkout (for example a reused path or symlink alias).
    }

    // Priority 2: Path-based match (`worktree.worktree_path` or `workdir`).
    if path_candidates.is_empty() {
        return Vec::new();
    }
    let mut bindings = Vec::new();
    let mut seen_root_ids = HashSet::new();
    for path_candidate in path_candidates {
        let matched_roots = root_index.match_most_specific_prepared(path_candidate);
        for root in matched_roots {
            if let Some(expected_root) = query.execution_root_id.as_deref() {
                if root.execution_root_id != expected_root {
                    continue;
                }
            }
            if !seen_root_ids.insert(root.execution_root_id.clone()) {
                continue;
            }
            let same_explicit_root =
                explicit_root_id.is_none_or(|explicit| explicit == root.execution_root_id.as_str());
            let resolved_generation = if same_explicit_root {
                explicit_generation.clone()
            } else {
                None
            };
            bindings.push(TaskRootBinding {
                execution_root_id: Some(root.execution_root_id.clone()),
                execution_root_path: Some(root.filesystem_path.clone()),
                root_generation: resolved_generation.clone().or_else(|| {
                    root_index
                        .root_generation(&root.execution_root_id)
                        .map(str::to_owned)
                }),
                intent,
                // Path-only or alias-root match cannot prove exclusion of
                // another generation at the same path.
                generation_unproven: resolved_generation.is_none(),
            });
        }
    }
    bindings
}

#[allow(clippy::too_many_arguments)]
fn collect_durable_executions(
    nonterminal_turns: &[(String, String, Option<u64>)],
    open_attempts: &[(String, String, Option<u64>)],
    pending_or_invalid_tools: &[LoadedToolRow],
    active_by_agent: &HashMap<String, ActiveWorkspaceEntry>,
    attached_agents: &HashSet<String>,
    legacy_agents: &HashSet<String>,
    root_index: &WorkspaceRootIndex,
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    live_executions: &[WorkspaceExecutionObservation],
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    // 1. Non-terminal turns (`terminal_kind IS NULL`).
    for (turn_id, agent_id, incarnation) in nonterminal_turns {
        collect_durable_agent_execution(
            agent_id,
            *incarnation,
            turn_id,
            WorkspaceExecutionSource::DurableTurn,
            active_by_agent,
            attached_agents,
            legacy_agents,
            root_index,
            identities,
            query,
            live_executions,
            builder,
        )?;
    }

    // 2. Open execution protocol attempts (`lifecycle_state = 'open'`).
    for (attempt_id, agent_id, incarnation) in open_attempts {
        collect_durable_agent_execution(
            agent_id,
            *incarnation,
            attempt_id,
            WorkspaceExecutionSource::DurableAttempt,
            active_by_agent,
            attached_agents,
            legacy_agents,
            root_index,
            identities,
            query,
            live_executions,
            builder,
        )?;
    }

    // 3. Pending external tool executions (`status = 'pending'`), matched against
    //    `idx_tool_executions_pending_candidates` so historical completed rows
    //    are never scanned while corrupt rows stay fail-closed.
    for row in pending_or_invalid_tools {
        match row {
            LoadedToolRow::Malformed {
                evidence_id,
                agent_id,
                detail,
            } => {
                let relevant_agent = active_by_agent.contains_key(agent_id)
                    || attached_agents.contains(agent_id)
                    || query.holder_agent_id.as_deref() == Some(agent_id.as_str());
                if relevant_agent {
                    builder.record_uncertainty(WorkspaceUsageUncertainty::MalformedEvidence {
                        source: "tool_executions".into(),
                        record_id: evidence_id.clone(),
                        detail: detail.clone(),
                    });
                }
            }
            LoadedToolRow::Pending {
                evidence_id,
                agent_id,
                explicit_incarnation,
                explicit_workdir,
            } => {
                if let Some(workdir) = explicit_workdir.as_ref() {
                    let matched_roots = root_index.match_most_specific_prepared(workdir);
                    if matched_roots.is_empty() {
                        continue;
                    }
                    let (incarnation, visibility) = resolve_holder_incarnation(
                        agent_id,
                        *explicit_incarnation,
                        identities,
                        "tool_executions",
                        evidence_id,
                        builder,
                    )?;
                    if !matches_holder_filter(
                        query,
                        agent_id,
                        incarnation,
                        "tool_executions",
                        evidence_id,
                        builder,
                    ) {
                        continue;
                    }
                    for root in matched_roots {
                        if let Some(expected_root) = query.execution_root_id.as_deref() {
                            if root.execution_root_id != expected_root {
                                continue;
                            }
                        }
                        let generation = root_index
                            .root_generation(&root.execution_root_id)
                            .map(str::to_owned);
                        if query.root_generation.is_some() {
                            // A pending tool execution carries workdir, not a
                            // checkout generation token.
                            builder.record_uncertainty(
                                WorkspaceUsageUncertainty::RootGenerationUnknown {
                                    execution_root_id: Some(root.execution_root_id.clone()),
                                    source: "tool_executions".into(),
                                    record_id: evidence_id.clone(),
                                },
                            );
                        }
                        builder.record_holder(
                            agent_id.clone(),
                            incarnation,
                            query.workspace_id.clone(),
                            Some(root.execution_root_id.clone()),
                            Some(root.filesystem_path.clone()),
                            generation,
                            WorkspaceUsageIntent::Write,
                            WorkspaceUsageReason::InFlightExecution {
                                execution_id: evidence_id.clone(),
                                source: WorkspaceExecutionSource::DurablePendingTool,
                                state: WorkspaceExecutionState::Running,
                            },
                            visibility,
                        );
                    }
                } else {
                    collect_durable_agent_execution(
                        agent_id,
                        *explicit_incarnation,
                        evidence_id,
                        WorkspaceExecutionSource::DurablePendingTool,
                        active_by_agent,
                        attached_agents,
                        legacy_agents,
                        root_index,
                        identities,
                        query,
                        live_executions,
                        builder,
                    )?;
                }
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_durable_agent_execution(
    agent_id: &str,
    explicit_incarnation: Option<u64>,
    execution_id: &str,
    source: WorkspaceExecutionSource,
    active_by_agent: &HashMap<String, ActiveWorkspaceEntry>,
    attached_agents: &HashSet<String>,
    legacy_agents: &HashSet<String>,
    root_index: &WorkspaceRootIndex,
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    live_executions: &[WorkspaceExecutionObservation],
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    // If a live execution observation already binds this exact execution_id,
    // let the live observation carry its exact root and state (unless the live
    // observation claims Exited while durable state is still open, in which
    // case we still treat durable state as unconfirmed).
    if live_executions.iter().any(|obs| {
        obs.execution_id == execution_id
            && obs.holder_agent_id == agent_id
            && obs.state != WorkspaceExecutionState::Exited
    }) {
        return Ok(());
    }

    let is_relevant = active_by_agent.contains_key(agent_id)
        || attached_agents.contains(agent_id)
        || legacy_agents.contains(agent_id);
    if !is_relevant {
        return Ok(());
    }

    let (incarnation, visibility) = resolve_holder_incarnation(
        agent_id,
        explicit_incarnation,
        identities,
        "durable_execution",
        execution_id,
        builder,
    )?;
    if !matches_holder_filter(
        query,
        agent_id,
        incarnation,
        "durable_execution",
        execution_id,
        builder,
    ) {
        return Ok(());
    }

    if let Some(active) = active_by_agent.get(agent_id) {
        if let Some(expected_root) = query.execution_root_id.as_deref() {
            if active.execution_root_id != expected_root {
                return Ok(());
            }
        }
        let generation = root_index
            .root_generation(&active.execution_root_id)
            .map(str::to_owned);
        if !matches_root_generation(
            query,
            generation.as_deref(),
            Some(&active.execution_root_id),
            "durable_execution",
            execution_id,
            builder,
        ) {
            return Ok(());
        }
        builder.record_holder(
            agent_id.to_string(),
            incarnation,
            active.workspace_id.clone(),
            Some(active.execution_root_id.clone()),
            Some(active.execution_root.clone()),
            generation,
            active.access_mode.usage_intent(),
            WorkspaceUsageReason::InFlightExecution {
                execution_id: execution_id.to_string(),
                source,
                state: WorkspaceExecutionState::Running,
            },
            visibility,
        );
        return Ok(());
    }

    // The agent is attached to this workspace (or has a legacy worktree path),
    // has no active workspace selection (for example after Stop cleared the
    // binding), yet still has an open durable execution whose root cannot be
    // proven. Never collapse unknown association to empty.
    builder.record_uncertainty(WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
        execution_id: execution_id.to_string(),
        source,
        holder_agent_id: agent_id.to_string(),
        holder_incarnation: incarnation,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_live_execution_observation(
    connection: &Connection,
    registered_root_workspaces: &mut HashMap<String, Option<String>>,
    observation: &WorkspaceExecutionObservation,
    attached_agents: &HashSet<String>,
    root_index: &WorkspaceRootIndex,
    identities: &mut IdentityCache<'_>,
    query: &WorkspaceUsageQuery,
    builder: &mut UsageViewBuilder,
) -> Result<()> {
    if observation.state == WorkspaceExecutionState::Exited {
        return Ok(());
    }

    let target_root = query
        .execution_root_id
        .as_deref()
        .and_then(|id| root_index.get_prepared(id));
    let obs_prepared_path = observation
        .execution_root_path
        .as_deref()
        .map(PreparedPath::new);
    let path_aliases_target = target_root.is_some_and(|target| {
        obs_prepared_path
            .as_ref()
            .is_some_and(|path| path.matches_checkout(&target.path))
    });

    // Check workspace association.
    let explicit_ws = observation.workspace_id.as_deref();
    if let Some(ws) = explicit_ws {
        if ws != query.workspace_id && !path_aliases_target {
            return Ok(());
        }
    }

    // Resolve root by explicit ID or path.
    let resolved_root_id = observation.execution_root_id.clone().or_else(|| {
        obs_prepared_path.as_ref().and_then(|path| {
            let matched = root_index.match_most_specific_prepared(path);
            if let Some(expected_root) = query.execution_root_id.as_deref() {
                if let Some(exact) = matched
                    .iter()
                    .find(|entry| entry.execution_root_id == expected_root)
                {
                    return Some(exact.execution_root_id.clone());
                }
            }
            (matched.len() == 1).then(|| matched[0].execution_root_id.clone())
        })
    });

    // If `workspace_id` was omitted, verify whether an explicit `execution_root_id`
    // belongs to another registered workspace before attributing or flagging it.
    if explicit_ws.is_none() && !path_aliases_target {
        if let Some(root_id) = resolved_root_id.as_deref() {
            let belongs_here = root_index.get(root_id).is_some()
                || root_id == format!("canonical_root:{}", query.workspace_id);
            if !belongs_here {
                let registered_ws = match registered_root_workspaces.get(root_id) {
                    Some(cached) => cached.as_deref(),
                    None => {
                        let looked_up: Option<String> = connection
                            .query_row(
                                "SELECT workspace_id FROM execution_root_entries WHERE execution_root_id = ?1",
                                [root_id],
                                |row| row.get(0),
                            )
                            .ok();
                        registered_root_workspaces
                            .entry(root_id.to_string())
                            .or_insert(looked_up)
                            .as_deref()
                    }
                };
                if registered_ws.is_some_and(|ws| ws != query.workspace_id) {
                    return Ok(());
                }
            }
        }
    }

    let (incarnation, visibility) = resolve_holder_incarnation(
        &observation.holder_agent_id,
        observation.holder_incarnation,
        identities,
        "live_execution",
        &observation.execution_id,
        builder,
    )?;
    if !matches_holder_filter(
        query,
        &observation.holder_agent_id,
        incarnation,
        "live_execution",
        &observation.execution_id,
        builder,
    ) {
        return Ok(());
    }

    // Unknown workspace or unknown root association for a live execution.
    if explicit_ws.is_none() && resolved_root_id.is_none() {
        let could_touch_workspace = observation.execution_root_path.is_none()
            || attached_agents.contains(&observation.holder_agent_id);
        if could_touch_workspace {
            builder.record_uncertainty(WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
                execution_id: observation.execution_id.clone(),
                source: WorkspaceExecutionSource::LiveObservation,
                holder_agent_id: observation.holder_agent_id.clone(),
                holder_incarnation: incarnation,
            });
            if observation.state == WorkspaceExecutionState::ExitUnknown {
                builder.record_uncertainty(WorkspaceUsageUncertainty::ExecutionExitUnknown {
                    execution_id: observation.execution_id.clone(),
                    holder_agent_id: observation.holder_agent_id.clone(),
                    holder_incarnation: incarnation,
                    execution_root_id: None,
                });
            }
        }
        return Ok(());
    }

    if let Some(expected_root) = query.execution_root_id.as_deref() {
        match resolved_root_id.as_deref() {
            Some(actual_root) if actual_root != expected_root && !path_aliases_target => {
                return Ok(());
            }
            None if !path_aliases_target => {
                // Workspace matches `query.workspace_id`, but root association is unknown.
                builder.record_uncertainty(
                    WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
                        execution_id: observation.execution_id.clone(),
                        source: WorkspaceExecutionSource::LiveObservation,
                        holder_agent_id: observation.holder_agent_id.clone(),
                        holder_incarnation: incarnation,
                    },
                );
                if observation.state == WorkspaceExecutionState::ExitUnknown {
                    builder.record_uncertainty(WorkspaceUsageUncertainty::ExecutionExitUnknown {
                        execution_id: observation.execution_id.clone(),
                        holder_agent_id: observation.holder_agent_id.clone(),
                        holder_incarnation: incarnation,
                        execution_root_id: None,
                    });
                }
                return Ok(());
            }
            _ => {}
        }
    }

    let resolved_generation = observation.root_generation.clone().or_else(|| {
        resolved_root_id
            .as_deref()
            .and_then(|root_id| root_index.root_generation(root_id))
            .map(str::to_owned)
    });
    if !matches_root_generation(
        query,
        resolved_generation.as_deref(),
        resolved_root_id.as_deref(),
        "live_execution",
        &observation.execution_id,
        builder,
    ) {
        return Ok(());
    }

    if observation.state == WorkspaceExecutionState::ExitUnknown {
        builder.record_uncertainty(WorkspaceUsageUncertainty::ExecutionExitUnknown {
            execution_id: observation.execution_id.clone(),
            holder_agent_id: observation.holder_agent_id.clone(),
            holder_incarnation: incarnation,
            execution_root_id: resolved_root_id.clone(),
        });
    }

    let resolved_path = observation.execution_root_path.clone().or_else(|| {
        resolved_root_id
            .as_deref()
            .and_then(|root_id| root_index.get(root_id))
            .map(|entry| entry.filesystem_path.clone())
    });

    builder.record_holder(
        observation.holder_agent_id.clone(),
        incarnation,
        query.workspace_id.clone(),
        resolved_root_id,
        resolved_path,
        resolved_generation,
        observation.intent.unwrap_or(WorkspaceUsageIntent::Write),
        WorkspaceUsageReason::InFlightExecution {
            execution_id: observation.execution_id.clone(),
            source: WorkspaceExecutionSource::LiveObservation,
            state: observation.state,
        },
        visibility,
    );
    Ok(())
}

/// Identifies the caller's own currently executing turn/run when `RemoveWorktree`
/// is invoked as a built-in tool inside that turn. Never exempts live checkout
/// executions (`LiveObservation`), pending tools, nonterminal tasks, or unknown
/// exits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WorktreeCleanupSelfTurn<'a> {
    pub agent_id: &'a str,
    pub incarnation: u64,
    pub run_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
}

impl WorktreeCleanupSelfTurn<'_> {
    fn allows_durable_reason(
        self,
        holder: &WorkspaceUsageHolderIdentity,
        execution_id: &str,
        source: WorkspaceExecutionSource,
    ) -> bool {
        if holder.agent_id != self.agent_id || holder.incarnation != Some(self.incarnation) {
            return false;
        }
        match source {
            WorkspaceExecutionSource::DurableRun => self.run_id == Some(execution_id),
            WorkspaceExecutionSource::DurableTurn => self.turn_id == Some(execution_id),
            WorkspaceExecutionSource::DurableAttempt => self.run_id.is_some(),
            WorkspaceExecutionSource::LiveObservation
            | WorkspaceExecutionSource::DurablePendingTool => false,
        }
    }

    fn allows_association_uncertainty(
        self,
        holder_agent_id: &str,
        holder_incarnation: Option<u64>,
        execution_id: &str,
        source: WorkspaceExecutionSource,
    ) -> bool {
        if holder_agent_id != self.agent_id || holder_incarnation != Some(self.incarnation) {
            return false;
        }
        match source {
            WorkspaceExecutionSource::DurableRun => self.run_id == Some(execution_id),
            WorkspaceExecutionSource::DurableTurn => self.turn_id == Some(execution_id),
            WorkspaceExecutionSource::DurableAttempt => self.run_id.is_some(),
            WorkspaceExecutionSource::LiveObservation
            | WorkspaceExecutionSource::DurablePendingTool => false,
        }
    }
}

/// Exact child references that an in-progress handoff transaction is about to
/// detach atomically while holding the real-checkout cleanup lease.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WorktreeCleanupChildDetach<'a> {
    pub agent_id: &'a str,
    pub incarnation: u64,
    pub allow_active_selection: bool,
    pub allow_legacy_session_path: Option<&'a Path>,
}

/// Narrow, explicit exemptions allowed when evaluating `#5840`'s internal
/// `WorkspaceUsageView` for cleanup or handoff safety.
#[derive(Debug, Clone, Copy)]
pub(crate) enum WorktreeCleanupAllowance<'a> {
    /// Strict: zero live references and `Complete` snapshot required.
    None,
    /// Explicit `RemoveWorktree` (pre-switch or post-switch).
    ExplicitRemove {
        caller_self_turn: Option<WorktreeCleanupSelfTurn<'a>>,
        /// Pre-switch only: caller's own active selection on this exact root.
        allow_caller_active_selection: Option<(&'a str, u64, &'a str)>,
    },
    /// Automatic task-worktree completion or OriginalStop handoff/cleanup.
    FinishingTask {
        task_id: &'a str,
        owner_agent_id: &'a str,
        owner_incarnation: Option<u64>,
        expected_generation_token: Option<&'a str>,
        /// Before atomic handoff detaches the drained child, allow ONLY that
        /// exact child incarnation's active selection / matching legacy session
        /// being detached in this transaction.
        allow_child_projection_before_detach: Option<WorktreeCleanupChildDetach<'a>>,
        /// Only for `OriginalStop` after `require_original_stop_worktree_cleanup_tx`
        /// verified `TaskStopWorktreeProducerExit` proving the tombstoned child
        /// incarnation's runtime fleet and OS process groups have exited.
        /// Never exempts `LiveObservation`, `ExecutionExitUnknown`, or
        /// `DurablePendingTool`.
        drained_aborted_child: Option<(&'a str, u64)>,
    },
}

/// Shared internal safety check for explicit removal, automatic worktree
/// cleanup, and task handoff (#5841).
///
/// Built strictly on `#5840`'s `query_workspace_usage_on` inside the caller's
/// SQLite snapshot/transaction:
/// - Never consults `workspace_occupancies` to prove ownership or absence.
/// - Never applies external display/visibility filtering.
/// - Rejects sibling active `execution_root_entries` pointing to the same real
///   checkout (including symlink aliases).
/// - Rejects any non-exempt holder, nonterminal task, switched-away/in-flight
///   execution, cancelling/exit-unknown state, or incomplete snapshot.
pub(crate) fn check_worktree_real_references_on(
    connection: &Connection,
    expected: &ExecutionRootEntry,
    live_executions: &[WorkspaceExecutionObservation],
    allowance: WorktreeCleanupAllowance<'_>,
) -> Result<WorkspaceUsageView> {
    let current = crate::runtime_db::ExecutionRootEntryRepository::get_on(
        connection,
        &expected.execution_root_id,
    )?;
    anyhow::ensure!(
        current.as_ref() == Some(expected) && expected.removed_at.is_none(),
        "execution root registration changed during cleanup"
    );

    // Reject any competing active registration pointing at or inside this
    // real checkout (including symlink aliases).
    {
        let mut stmt = connection.prepare(
            "SELECT execution_root_id, filesystem_path
             FROM execution_root_entries
             WHERE execution_root_id != ?1 AND removed_at IS NULL",
        )?;
        let mut rows = stmt.query([&expected.execution_root_id])?;
        while let Some(row) = rows.next()? {
            let other_id: String = row.get(0)?;
            let other_path: String = row.get(1)?;
            let other_path = Path::new(&other_path);
            if path_matches_checkout(other_path, &expected.filesystem_path)
                || path_matches_checkout(&expected.filesystem_path, other_path)
            {
                anyhow::bail!(
                    "competing active execution root `{other_id}` references the same checkout"
                );
            }
        }
    }

    let query = WorkspaceUsageQuery::for_workspace(&expected.workspace_id)
        .with_execution_root(&expected.execution_root_id);
    let view = query_workspace_usage_on(connection, &query, live_executions)?;

    // When `FinishingTask` is supplied, verify from the same SQLite snapshot
    // whether that exact task matches `(task_id, owner_agent_id, execution_root_id, generation_token)`.
    let exact_finishing_task_verified = match allowance {
        WorktreeCleanupAllowance::FinishingTask {
            task_id,
            owner_agent_id,
            expected_generation_token: Some(expected_token),
            ..
        } => {
            let matches_exact: bool = connection.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tasks
                    WHERE task_id = ?1
                      AND owner_agent_id = ?2
                      AND json_extract(payload_json, '$.detail.worktree.registration.execution_root_id') = ?3
                      AND json_extract(payload_json, '$.detail.worktree.registration.generation_token') = ?4
                )",
                params![task_id, owner_agent_id, expected.execution_root_id, expected_token],
                |row| row.get(0),
            )?;
            matches_exact
        }
        _ => false,
    };

    let verified_drained_aborted_child = match allowance {
        WorktreeCleanupAllowance::FinishingTask {
            drained_aborted_child: Some((child_id, child_incarnation)),
            ..
        } => {
            let is_deleted_same_incarnation: bool = connection.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM agent_identities
                    WHERE agent_id = ?1
                      AND status = 'deleted'
                      AND COALESCE(json_extract(payload_json, '$.incarnation'), 1) = ?2
                )",
                params![child_id, child_incarnation],
                |row| row.get(0),
            )?;
            let current_run_id: Option<String> = if is_deleted_same_incarnation {
                connection
                    .query_row(
                        "SELECT current_run_id FROM agent_states WHERE agent_id = ?1",
                        [child_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten()
            } else {
                None
            };
            is_deleted_same_incarnation.then_some((child_id, child_incarnation, current_run_id))
        }
        _ => None,
    };

    let allows_aborted_child_durable_exec = |holder_agent_id: &str,
                                             holder_incarnation: Option<u64>,
                                             execution_id: &str,
                                             source: WorkspaceExecutionSource|
     -> bool {
        let Some((child_id, child_incarnation, current_run_id)) =
            verified_drained_aborted_child.as_ref()
        else {
            return false;
        };
        if holder_agent_id != *child_id {
            return false;
        }
        match source {
            WorkspaceExecutionSource::DurableRun => {
                current_run_id.as_deref() == Some(execution_id)
                    && holder_incarnation.is_none_or(|inc| inc == *child_incarnation)
            }
            WorkspaceExecutionSource::DurableTurn | WorkspaceExecutionSource::DurableAttempt => {
                holder_incarnation == Some(*child_incarnation)
            }
            WorkspaceExecutionSource::LiveObservation
            | WorkspaceExecutionSource::DurablePendingTool => false,
        }
    };

    for uncertainty in &view.uncertainties {
        let allowed = match (allowance, uncertainty) {
            (
                WorktreeCleanupAllowance::ExplicitRemove {
                    caller_self_turn: Some(self_turn),
                    ..
                },
                WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
                    execution_id,
                    source,
                    holder_agent_id,
                    holder_incarnation,
                },
            ) => self_turn.allows_association_uncertainty(
                holder_agent_id,
                *holder_incarnation,
                execution_id,
                *source,
            ),
            (
                WorktreeCleanupAllowance::FinishingTask { .. },
                WorkspaceUsageUncertainty::ExecutionAssociationUnknown {
                    execution_id,
                    source,
                    holder_agent_id,
                    holder_incarnation,
                },
            ) => allows_aborted_child_durable_exec(
                holder_agent_id,
                *holder_incarnation,
                execution_id,
                *source,
            ),
            (
                WorktreeCleanupAllowance::FinishingTask {
                    task_id,
                    owner_agent_id,
                    owner_incarnation,
                    ..
                },
                WorkspaceUsageUncertainty::HolderIncarnationUnknown {
                    holder_agent_id,
                    source,
                    record_id,
                },
            ) => {
                (owner_incarnation.is_none()
                    && exact_finishing_task_verified
                    && source == "tasks"
                    && holder_agent_id == owner_agent_id
                    && record_id == task_id)
                    || verified_drained_aborted_child.as_ref().is_some_and(
                        |(child_id, _, current_run_id)| {
                            source == "durable_execution"
                                && holder_agent_id == *child_id
                                && current_run_id.as_deref() == Some(record_id.as_str())
                        },
                    )
            }
            _ => false,
        };
        if !allowed {
            anyhow::bail!(
                "execution root `{}` still has incomplete or uncertain live references: {uncertainty:?}",
                expected.execution_root_id
            );
        }
    }

    for holder in &view.holders {
        for reason in &holder.reasons {
            let allowed = match (allowance, reason) {
                (WorktreeCleanupAllowance::None, _) => false,
                (
                    WorktreeCleanupAllowance::ExplicitRemove {
                        allow_caller_active_selection: Some((caller_id, caller_inc, target_root)),
                        ..
                    },
                    WorkspaceUsageReason::ActiveSelection {
                        execution_root_id, ..
                    },
                ) => {
                    holder.holder.agent_id == caller_id
                        && holder.holder.incarnation == Some(caller_inc)
                        && execution_root_id == target_root
                }
                (
                    WorktreeCleanupAllowance::ExplicitRemove {
                        allow_caller_active_selection: Some((caller_id, caller_inc, _)),
                        ..
                    },
                    WorkspaceUsageReason::LegacyWorktreeSession { worktree_path },
                ) => {
                    // Only allow the caller's own matching worktree_session when
                    // the caller also holds the exact active selection being switched away.
                    holder.holder.agent_id == caller_id
                        && holder.holder.incarnation == Some(caller_inc)
                        && normalize_or_raw(worktree_path)
                            == normalize_or_raw(&expected.filesystem_path)
                        && holder.reasons.iter().any(|r| {
                            matches!(
                                r,
                                WorkspaceUsageReason::ActiveSelection { execution_root_id, .. }
                                    if execution_root_id == &expected.execution_root_id
                            )
                        })
                }
                (
                    WorktreeCleanupAllowance::ExplicitRemove {
                        caller_self_turn: Some(self_turn),
                        ..
                    },
                    WorkspaceUsageReason::InFlightExecution {
                        execution_id,
                        source,
                        state: WorkspaceExecutionState::Running,
                    },
                ) => self_turn.allows_durable_reason(&holder.holder, execution_id, *source),
                (
                    WorktreeCleanupAllowance::FinishingTask {
                        task_id,
                        owner_agent_id,
                        owner_incarnation,
                        ..
                    },
                    WorkspaceUsageReason::NonterminalTask {
                        task_id: seen_task_id,
                        ..
                    },
                ) => {
                    exact_finishing_task_verified
                        && seen_task_id == task_id
                        && holder.holder.agent_id == owner_agent_id
                        && owner_incarnation.is_none_or(|expected_inc| {
                            holder.holder.incarnation == Some(expected_inc)
                        })
                }
                (
                    WorktreeCleanupAllowance::FinishingTask { .. },
                    WorkspaceUsageReason::InFlightExecution {
                        execution_id,
                        source,
                        state: WorkspaceExecutionState::Running,
                    },
                ) => allows_aborted_child_durable_exec(
                    &holder.holder.agent_id,
                    holder.holder.incarnation,
                    execution_id,
                    *source,
                ),
                (
                    WorktreeCleanupAllowance::FinishingTask {
                        allow_child_projection_before_detach: Some(child_detach),
                        ..
                    },
                    WorkspaceUsageReason::ActiveSelection {
                        execution_root_id, ..
                    },
                ) => {
                    child_detach.allow_active_selection
                        && holder.holder.agent_id == child_detach.agent_id
                        && holder.holder.incarnation == Some(child_detach.incarnation)
                        && execution_root_id == &expected.execution_root_id
                }
                (
                    WorktreeCleanupAllowance::FinishingTask {
                        allow_child_projection_before_detach: Some(child_detach),
                        ..
                    },
                    WorkspaceUsageReason::LegacyWorktreeSession { worktree_path },
                ) => child_detach
                    .allow_legacy_session_path
                    .is_some_and(|expected_path| {
                        holder.holder.agent_id == child_detach.agent_id
                            && holder.holder.incarnation == Some(child_detach.incarnation)
                            && normalize_or_raw(worktree_path) == normalize_or_raw(expected_path)
                    }),
                _ => false,
            };
            if !allowed {
                anyhow::bail!(
                    "execution root `{}` still has a live reference held by `{}` ({reason:?})",
                    expected.execution_root_id,
                    holder.holder.agent_id
                );
            }
        }
    }

    Ok(view)
}
