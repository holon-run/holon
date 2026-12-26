use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Result};

use crate::{
    runtime_db::workspace_context::WorkspaceContext,
    storage::AppStorage,
    system::{
        EffectiveExecution, ExecutionProfile, ExecutionRootRef, ExecutionScopeKind,
        ExecutionSnapshot, WorkspaceAccessMode, WorkspaceEffectiveAccess, WorkspaceProjectionKind,
        WorkspaceUsageIntent, WorkspaceView,
    },
    types::{
        agent_home_workspace_id, ActiveWorkspaceEntry, AgentState, ExecutionRootEntry,
        WorkspaceEntry, AGENT_HOME_WORKSPACE_ID,
    },
};

pub(crate) mod usage;

#[allow(unused_imports)]
pub(crate) use usage::{
    canonicalize_with_ancestor, check_worktree_real_references_on, normalize_or_raw,
    path_matches_checkout, query_workspace_display_usage, query_workspace_display_usage_batch,
    query_workspace_display_usage_batch_on, query_workspace_usage, query_workspace_usage_batch,
    query_workspace_usage_batch_on, query_workspace_usage_on, WorkspaceExecutionObservation,
    WorkspaceExecutionSource, WorkspaceExecutionState, WorkspaceUsageCompleteness,
    WorkspaceUsageDisplayHolder, WorkspaceUsageDisplayPolicy, WorkspaceUsageDisplayReason,
    WorkspaceUsageDisplayView, WorkspaceUsageHolder, WorkspaceUsageHolderIdentity,
    WorkspaceUsageQuery, WorkspaceUsageReason, WorkspaceUsageUncertainty, WorkspaceUsageView,
    WorktreeCleanupAllowance, WorktreeCleanupChildDetach, WorktreeCleanupSelfTurn,
};

/// Resolve effective workspace access from the agent's current active binding
/// and attached workspace grants, completely independent of legacy
/// `workspace_occupancies` records.
///
/// Missing active selection, foreign `agent_home:*` bindings, or unattached
/// project workspaces resolve to `Unauthorized` rather than defaulting to
/// write. A declared usage intent can narrow a writable grant to `ReadOnly`
/// but can never elevate `ReadOnly` or `Unauthorized`.
pub(crate) fn effective_access_for_active_entry(
    agent_id: &str,
    attached_workspaces: &[String],
    active: Option<&ActiveWorkspaceEntry>,
    declared_intent: Option<WorkspaceUsageIntent>,
) -> WorkspaceEffectiveAccess {
    let Some(entry) = active else {
        return WorkspaceEffectiveAccess::Unauthorized;
    };
    let own_agent_home = agent_home_workspace_id(agent_id);
    if entry.workspace_id.starts_with("agent_home:") && entry.workspace_id != own_agent_home {
        return WorkspaceEffectiveAccess::Unauthorized;
    }
    let is_own_agent_home =
        entry.workspace_id == own_agent_home || entry.workspace_id == AGENT_HOME_WORKSPACE_ID;
    if !is_own_agent_home
        && !attached_workspaces
            .iter()
            .any(|workspace_id| workspace_id == &entry.workspace_id)
    {
        return WorkspaceEffectiveAccess::Unauthorized;
    }
    WorkspaceEffectiveAccess::from_access_mode(Some(entry.access_mode))
        .apply_intent(declared_intent)
}

pub(crate) fn resolve_effective_workspace_access(
    state: &AgentState,
    declared_intent: Option<WorkspaceUsageIntent>,
) -> WorkspaceEffectiveAccess {
    effective_access_for_active_entry(
        &state.id,
        &state.attached_workspaces,
        state.active_workspace_entry.as_ref(),
        declared_intent,
    )
}

pub(crate) fn build_execution_root_id(
    workspace_id: &str,
    projection_kind: WorkspaceProjectionKind,
    execution_root: &Path,
) -> Result<String> {
    Ok(match projection_kind {
        WorkspaceProjectionKind::CanonicalRoot => {
            format!("canonical_root:{workspace_id}")
        }
        WorkspaceProjectionKind::GitWorktreeRoot => format!(
            "git_worktree_root:{workspace_id}:{}",
            crate::system::workspace::normalize_path(execution_root)?.display()
        ),
    })
}

pub(crate) fn agent_home_workspace_entry(data_dir: &Path, agent_id: &str) -> WorkspaceEntry {
    let mut entry = WorkspaceEntry::new(
        agent_home_workspace_id(agent_id),
        data_dir.to_path_buf(),
        Some("AgentHome".into()),
    );
    entry.workspace_alias = Some(AGENT_HOME_WORKSPACE_ID.into());
    entry.workspace_kind = Some("agent_home".into());
    entry.owner_agent_id = Some(agent_id.to_string());
    entry
}

pub(crate) fn canonicalize_agent_home_bindings(
    state: &mut AgentState,
    data_dir: &Path,
    agent_id: &str,
) -> Result<bool> {
    let canonical_id = agent_home_workspace_id(agent_id);
    let mut changed = false;

    if let Some(previous_entry) = state
        .active_workspace_entry
        .as_ref()
        .filter(|entry| entry.workspace_id == AGENT_HOME_WORKSPACE_ID)
    {
        let access_mode = previous_entry.access_mode;
        let mut entry = canonical_agent_home_active_entry(data_dir, agent_id, access_mode)?;
        if previous_entry.cwd.starts_with(&entry.execution_root) {
            entry.cwd = previous_entry.cwd.clone();
        }
        state.active_workspace_entry = Some(entry);
        state.worktree_session = None;
        changed = true;
    }

    let mut next = Vec::with_capacity(state.attached_workspaces.len().max(1));
    for workspace_id in &state.attached_workspaces {
        let next_id = if workspace_id == AGENT_HOME_WORKSPACE_ID {
            changed = true;
            canonical_id.as_str()
        } else if workspace_id.starts_with("agent_home:") && workspace_id != &canonical_id {
            changed = true;
            continue;
        } else {
            workspace_id.as_str()
        };
        if !next.iter().any(|id| id == next_id) {
            next.push(next_id.to_string());
        } else {
            changed = true;
        }
    }

    if !next.iter().any(|id| id == &canonical_id) {
        next.insert(0, canonical_id);
        changed = true;
    } else if next.first() != Some(&canonical_id) {
        next.retain(|id| id != &canonical_id);
        next.insert(0, canonical_id);
        changed = true;
    }

    if changed {
        state.attached_workspaces = next;
        tracing::info!(
            agent_id = %agent_id,
            "workspace migration: canonicalized legacy AGENT_HOME_WORKSPACE_ID references"
        );
    }

    Ok(changed)
}

pub(crate) fn inherited_attached_workspaces_for_agent(
    parent_state: &AgentState,
    agent_id: &str,
) -> Vec<String> {
    let canonical_id = agent_home_workspace_id(agent_id);
    let mut inherited = Vec::with_capacity(parent_state.attached_workspaces.len().max(1));
    inherited.push(canonical_id);
    for workspace_id in &parent_state.attached_workspaces {
        if workspace_id == AGENT_HOME_WORKSPACE_ID || workspace_id.starts_with("agent_home:") {
            continue;
        }
        if !inherited.iter().any(|id| id == workspace_id) {
            inherited.push(workspace_id.clone());
        }
    }
    inherited
}

pub(crate) fn canonical_agent_home_active_entry(
    data_dir: &Path,
    agent_id: &str,
    access_mode: WorkspaceAccessMode,
) -> Result<ActiveWorkspaceEntry> {
    let workspace = agent_home_workspace_entry(data_dir, agent_id);
    let execution_root = crate::system::workspace::normalize_path(&workspace.workspace_anchor)?;
    let execution_root_id = build_execution_root_id(
        &workspace.workspace_id,
        WorkspaceProjectionKind::CanonicalRoot,
        &execution_root,
    )?;
    Ok(ActiveWorkspaceEntry {
        workspace_id: workspace.workspace_id,
        workspace_anchor: workspace.workspace_anchor,
        execution_root_id,
        execution_root: execution_root.clone(),
        projection_kind: WorkspaceProjectionKind::CanonicalRoot,
        access_mode,
        cwd: execution_root,
        occupancy_id: None,
        projection_metadata: None,
    })
}

pub(crate) fn detached_execution_root(storage: &AppStorage) -> PathBuf {
    storage.data_dir().to_path_buf()
}

pub(crate) fn execution_root_entry_from_active(
    active: &ActiveWorkspaceEntry,
    created_at: chrono::DateTime<chrono::Utc>,
    worktree: Option<crate::types::WorktreeArtifactMetadata>,
) -> ExecutionRootEntry {
    ExecutionRootEntry {
        execution_root_id: active.execution_root_id.clone(),
        workspace_id: active.workspace_id.clone(),
        filesystem_path: active.execution_root.clone(),
        root_kind: active.projection_kind,
        worktree,
        created_at,
        removed_at: None,
    }
}

/// Convert the active entry into an immutable `WorkspaceView`.
/// Centralizes the field mapping that was previously duplicated across
/// `workspace_view_from_state` and other call sites.
fn active_entry_workspace_view(
    entry: &ActiveWorkspaceEntry,
    effective_access: WorkspaceEffectiveAccess,
) -> Result<WorkspaceView> {
    let worktree_root = (entry.projection_kind == WorkspaceProjectionKind::GitWorktreeRoot)
        .then(|| entry.execution_root.clone());
    WorkspaceView::new(
        Some(entry.workspace_id.clone()),
        entry.workspace_anchor.clone(),
        entry.execution_root.clone(),
        entry.cwd.clone(),
        Some(entry.execution_root_id.clone()),
        effective_access.to_legacy_access_mode(),
        entry.projection_kind,
        worktree_root,
    )
}

pub(crate) fn workspace_view_from_state(
    state: &AgentState,
    detached_execution_root: PathBuf,
) -> Result<WorkspaceView> {
    if let Some(entry) = state.active_workspace_entry.as_ref() {
        let effective_access = resolve_effective_workspace_access(state, None);
        return active_entry_workspace_view(entry, effective_access);
    }

    let execution_root = detached_execution_root;
    WorkspaceView::new(
        None,
        execution_root.clone(),
        execution_root.clone(),
        execution_root.clone(),
        None,
        None,
        WorkspaceProjectionKind::CanonicalRoot,
        None,
    )
}

pub(crate) fn workspace_view_for_root(
    storage: &AppStorage,
    execution_root: PathBuf,
    cwd: PathBuf,
    worktree_root: Option<PathBuf>,
) -> Result<WorkspaceView> {
    let state = storage
        .read_agent()?
        .ok_or_else(|| anyhow!("agent state not found"))?;
    let workspace_id = state
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.workspace_id.clone());
    let workspace_anchor = state
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.workspace_anchor.clone())
        .unwrap_or_else(|| detached_execution_root(storage));
    let execution_root_id = state
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.execution_root_id.clone());
    let access_mode = resolve_effective_workspace_access(&state, None).to_legacy_access_mode();
    let projection_kind = if worktree_root.is_some() {
        WorkspaceProjectionKind::GitWorktreeRoot
    } else {
        WorkspaceProjectionKind::CanonicalRoot
    };
    WorkspaceView::new(
        workspace_id,
        workspace_anchor,
        execution_root,
        cwd,
        execution_root_id,
        access_mode,
        projection_kind,
        worktree_root,
    )
}

pub(crate) fn load_attached_workspace_entries(
    storage: &AppStorage,
) -> Result<Vec<(String, PathBuf)>> {
    let entries = storage.latest_workspace_entries()?;
    Ok(entries
        .into_iter()
        .map(|entry| (entry.workspace_id, entry.workspace_anchor))
        .collect())
}

pub(crate) fn load_attached_workspace_entries_for(
    storage: &AppStorage,
    attached_workspace_ids: &[String],
    workspace: &WorkspaceView,
) -> Result<Vec<(String, PathBuf)>> {
    Ok(select_attached_workspace_entries(
        &load_attached_workspace_entries(storage)?,
        attached_workspace_ids,
        workspace,
    ))
}

fn select_attached_workspace_entries(
    entries: &[(String, PathBuf)],
    attached_workspace_ids: &[String],
    workspace: &WorkspaceView,
) -> Vec<(String, PathBuf)> {
    let known_entries = entries.iter().cloned().collect::<HashMap<_, _>>();
    let active_workspace_id = workspace.workspace_id().map(ToString::to_string);
    let mut ordered_ids = Vec::new();

    if let Some(active_id) = active_workspace_id.as_ref() {
        if attached_workspace_ids.is_empty()
            || attached_workspace_ids.iter().any(|id| id == active_id)
        {
            ordered_ids.push(active_id.clone());
        }
    }

    for workspace_id in attached_workspace_ids {
        if !ordered_ids.iter().any(|id| id == workspace_id) {
            ordered_ids.push(workspace_id.clone());
        }
    }

    let mut resolved = Vec::new();
    for workspace_id in ordered_ids {
        if let Some(anchor) = known_entries.get(&workspace_id) {
            resolved.push((workspace_id, anchor.clone()));
        } else if active_workspace_id.as_deref() == Some(workspace_id.as_str()) {
            resolved.push((workspace_id, workspace.workspace_anchor().to_path_buf()));
        }
    }

    resolved
}

#[cfg(test)]
pub(crate) fn execution_snapshot_for_view(
    profile: ExecutionProfile,
    workspace: &WorkspaceView,
    attached_workspace_ids: &[String],
    storage: &AppStorage,
) -> ExecutionSnapshot {
    let attached_workspaces =
        load_attached_workspace_entries_for(storage, attached_workspace_ids, workspace)
            .unwrap_or_else(|_| {
                workspace
                    .workspace_id()
                    .map(|id| (id.to_string(), workspace.workspace_anchor().to_path_buf()))
                    .into_iter()
                    .collect()
            });

    execution_snapshot_with_attached_entries(profile, workspace, attached_workspaces)
}

/// Copy only this Agent's execution material from one committed registry view.
pub(crate) fn execution_snapshot_from_workspace_context(
    profile: &ExecutionProfile,
    workspace: &WorkspaceView,
    attached_workspace_ids: &[String],
    context: &WorkspaceContext,
) -> Result<ExecutionSnapshot> {
    let active_id = workspace.workspace_id().filter(|active| {
        attached_workspace_ids.is_empty() || attached_workspace_ids.iter().any(|id| id == active)
    });
    let capacity = attached_workspace_ids
        .len()
        .checked_add(usize::from(active_id.is_some()))
        .ok_or_else(|| anyhow!("ResourceExhausted: execution workspace slots"))?;
    let mut attached = Vec::<(String, PathBuf)>::new();
    attached
        .try_reserve_exact(capacity)
        .map_err(|_| anyhow!("ResourceExhausted: execution workspace allocation"))?;
    for id in active_id
        .into_iter()
        .chain(attached_workspace_ids.iter().map(String::as_str))
    {
        if attached.iter().any(|(selected, _)| selected == id) {
            continue;
        }
        let anchor = context.anchor(id)?.or_else(|| {
            (workspace.workspace_id() == Some(id)).then(|| workspace.workspace_anchor())
        });
        if let Some(anchor) = anchor {
            attached.push((id.to_owned(), anchor.to_path_buf()));
        }
    }

    let mut root_count = 0usize;
    for id in attached_workspace_ids {
        let roots = context.roots(id)?;
        root_count = root_count
            .checked_add(roots.len())
            .ok_or_else(|| anyhow!("ResourceExhausted: execution root records"))?;
    }
    let mut execution =
        execution_snapshot_with_attached_entries(profile.clone(), workspace, attached);
    execution
        .execution_roots
        .try_reserve_exact(root_count)
        .map_err(|_| anyhow!("ResourceExhausted: execution root allocation"))?;
    for id in attached_workspace_ids {
        execution
            .execution_roots
            .extend_from_slice(context.roots(id)?);
    }
    Ok(execution)
}

fn execution_snapshot_with_attached_entries(
    profile: ExecutionProfile,
    workspace: &WorkspaceView,
    attached_workspaces: Vec<(String, PathBuf)>,
) -> ExecutionSnapshot {
    ExecutionSnapshot {
        policy: profile.policy_snapshot(),
        profile,
        attached_workspaces,
        workspace_id: workspace.workspace_id().map(ToString::to_string),
        workspace_anchor: workspace.workspace_anchor().to_path_buf(),
        execution_root: workspace.execution_root().to_path_buf(),
        cwd: workspace.cwd().to_path_buf(),
        execution_root_id: workspace.execution_root_id().map(ToString::to_string),
        projection_kind: if workspace.worktree_root().is_some() {
            Some(WorkspaceProjectionKind::GitWorktreeRoot)
        } else {
            Some(WorkspaceProjectionKind::CanonicalRoot)
        },
        access_mode: workspace.access_mode(),
        worktree_root: workspace.worktree_root().map(|path| path.to_path_buf()),
        execution_roots: Vec::new(),
    }
}

pub(crate) fn build_effective_execution(
    storage: &AppStorage,
    scope: ExecutionScopeKind,
    profile: ExecutionProfile,
    workspace: WorkspaceView,
    attached_workspace_ids: &[String],
) -> EffectiveExecution {
    let attached_workspaces =
        load_attached_workspace_entries_for(storage, attached_workspace_ids, &workspace)
            .unwrap_or_else(|_| {
                workspace
                    .workspace_id()
                    .map(|id| (id.to_string(), workspace.workspace_anchor().to_path_buf()))
                    .into_iter()
                    .collect()
            });

    EffectiveExecution {
        profile,
        workspace,
        scope,
        attached_workspaces,
    }
}

pub(crate) fn workspace_anchor_for_state_ref<'a>(state: &'a AgentState) -> Option<&'a Path> {
    state
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.workspace_anchor.as_path())
}

pub(crate) fn execution_root_sync(storage: &AppStorage) -> PathBuf {
    storage
        .read_agent()
        .ok()
        .flatten()
        .and_then(|state| {
            state
                .active_workspace_entry
                .as_ref()
                .map(|entry| entry.execution_root.clone())
                .or_else(|| {
                    state
                        .worktree_session
                        .as_ref()
                        .map(|worktree| worktree.worktree_path.clone())
                })
        })
        .unwrap_or_else(|| detached_execution_root(storage))
}

pub(crate) fn display_usage_to_wire(
    display: WorkspaceUsageDisplayView,
) -> crate::types::WorkspaceRootUsageView {
    let completeness = match display.completeness {
        WorkspaceUsageCompleteness::Complete => {
            crate::types::WorkspaceUsageCompletenessKind::Complete
        }
        WorkspaceUsageCompleteness::Incomplete => {
            crate::types::WorkspaceUsageCompletenessKind::Incomplete
        }
    };
    let visible_writers = display
        .holders
        .iter()
        .filter(|holder| holder.intent == WorkspaceUsageIntent::Write)
        .count();
    let total_writer_signals = visible_writers + usize::from(display.has_redacted_write_intent);
    let concurrent_write_warning = (total_writer_signals >= 2)
        .then(|| crate::types::WORKSPACE_CONCURRENT_WRITE_WARNING.to_string());
    let holders = display
        .holders
        .into_iter()
        .map(|holder| crate::types::WorkspaceUsageHolderView {
            agent_id: holder.holder.agent_id,
            incarnation: holder.holder.incarnation,
            workspace_id: holder.workspace_id,
            execution_root_id: holder.execution_root_id,
            execution_root_path: holder.execution_root_path,
            root_generation: holder.root_generation,
            intent: holder.intent,
            exclusive: false,
            reasons: holder
                .reasons
                .into_iter()
                .map(|reason| match reason {
                    WorkspaceUsageDisplayReason::ActiveSelection {
                        execution_root_id,
                        projection_kind,
                        intent,
                    } => crate::types::WorkspaceUsageReasonView::ActiveSelection {
                        execution_root_id,
                        projection_kind,
                        intent,
                        exclusive: false,
                    },
                    WorkspaceUsageDisplayReason::LegacyWorktreeSession { worktree_path } => {
                        crate::types::WorkspaceUsageReasonView::LegacyWorktreeSession {
                            worktree_path,
                        }
                    }
                    WorkspaceUsageDisplayReason::NonterminalTask {
                        task_id,
                        kind,
                        status,
                    } => crate::types::WorkspaceUsageReasonView::NonterminalTask {
                        task_id,
                        task_kind: kind,
                        status,
                    },
                    WorkspaceUsageDisplayReason::InFlightExecution {
                        execution_id,
                        source,
                        state,
                    } => crate::types::WorkspaceUsageReasonView::InFlightExecution {
                        execution_id,
                        source: match source {
                            WorkspaceExecutionSource::LiveObservation => "live_observation",
                            WorkspaceExecutionSource::DurableRun => "durable_run",
                            WorkspaceExecutionSource::DurableTurn => "durable_turn",
                            WorkspaceExecutionSource::DurableAttempt => "durable_attempt",
                            WorkspaceExecutionSource::DurablePendingTool => "durable_pending_tool",
                        }
                        .to_string(),
                        state: match state {
                            WorkspaceExecutionState::Running => "running",
                            WorkspaceExecutionState::Cancelling => "cancelling",
                            WorkspaceExecutionState::ExitUnknown => "exit_unknown",
                            WorkspaceExecutionState::Exited => "exited",
                        }
                        .to_string(),
                    },
                })
                .collect(),
        })
        .collect();
    crate::types::WorkspaceRootUsageView {
        workspace_id: display.workspace_id,
        execution_root_id: display.execution_root_id,
        completeness,
        exclusive: false,
        holders,
        redacted_holder_count: display.redacted_holder_count,
        has_redacted_write_intent: display.has_redacted_write_intent,
        uncertainty_count: display.uncertainty_count,
        uncertainty_kinds: display
            .uncertainty_kinds
            .into_iter()
            .map(str::to_string)
            .collect(),
        concurrent_write_warning,
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod usage_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod multi_writer_tests;
