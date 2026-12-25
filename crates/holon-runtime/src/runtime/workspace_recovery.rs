//! Contract 5080/4 foundation: pre-claim safety gate for a lost workspace
//! projection.
//!
//! Cold wakes and loaded dispatch share this gate before any queue claim.
//! A registered worktree root confirmed missing from the filesystem can
//! fall back to AgentHome without proving Git cleanup. Ambiguous or busy
//! cases block dispatch. The transactional commit lives in
//! `runtime_db::projection_recovery`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;

use super::RuntimeHandle;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::{
    AgentState, ExecutionRootEntry, ProjectionRecoveryNotice, ProjectionRecoveryPause,
    WorkspaceEntry,
};

/// Reason recorded when a lost projection is recovered back to AgentHome.
/// Operator confirmation permits new AgentHome work without clearing the marker.
pub(crate) const PROJECTION_RECOVERY_PAUSE_REASON: &str = "workspace_projection_missing";

/// The confirmed-lost projection a holder may recover from.
#[derive(Debug)]
pub(crate) struct RecoveredProjection {
    pub workspace_id: String,
    pub execution_root_id: String,
    pub execution_root: PathBuf,
    pub occupancies: Vec<(String, String)>,
    pub last_known_repo: Option<PathBuf>,
    pub last_known_branch: Option<String>,
    pub last_known_head_commit: Option<String>,
    pub unavailable_reason: String,
}

#[derive(Debug)]
pub(crate) enum ProjectionGateDecision {
    /// The active projection is usable, or no worktree projection is active;
    /// claiming may proceed.
    Proceed,
    /// Evidence is missing, ambiguous, unreadable, or business is still in
    /// flight: block dispatch without changing the active projection.
    Blocked {
        reason: &'static str,
        detail: serde_json::Value,
    },
    /// The directory entry is absent with no in-flight business.
    Recover(RecoveredProjection),
}

/// Pure pre-checks derived only from the state snapshot.
#[derive(Debug)]
pub(crate) enum ProjectionPreflight {
    Proceed,
    Blocked {
        reason: &'static str,
        detail: serde_json::Value,
    },
    WorktreeRoot,
}

pub(crate) fn state_preflight(state: &AgentState) -> ProjectionPreflight {
    // Operator confirmation releases dispatch in AgentHome, not the
    // separate hold on business admitted against the lost projection.
    if state
        .projection_recovery_pause
        .as_ref()
        .is_some_and(|pause| pause.agent_home_confirmed_at.is_none())
    {
        return ProjectionPreflight::Blocked {
            reason: "projection_recovery_pause",
            detail: json!({
                "agent_id": state.id,
                "pause": state.projection_recovery_pause,
            }),
        };
    }
    let Some(entry) = state.active_workspace_entry.as_ref() else {
        return ProjectionPreflight::Proceed;
    };
    if entry.projection_kind != WorkspaceProjectionKind::GitWorktreeRoot {
        return ProjectionPreflight::Proceed;
    }
    ProjectionPreflight::WorktreeRoot
}

pub(super) fn confirmed_agent_home(state: &AgentState) -> Option<&ProjectionRecoveryPause> {
    let pause = state.projection_recovery_pause.as_ref()?;
    let entry = state.active_workspace_entry.as_ref()?;
    (pause.agent_home_confirmed_at.is_some()
        && entry.projection_kind == WorkspaceProjectionKind::CanonicalRoot
        && entry.workspace_id == crate::types::agent_home_workspace_id(&state.id))
    .then_some(pause)
}

pub(super) fn is_new_agent_home_work(
    state: &AgentState,
    work: &crate::types::WorkItemRecord,
) -> bool {
    let Some(confirmed_at) = confirmed_agent_home(state).and_then(|p| p.agent_home_confirmed_at)
    else {
        return false;
    };
    // A WorkItem records its workspace, not its execution root. A preexisting
    // legacy row may also have defaulted to AgentHome; do not infer its root.
    work.agent_id == state.id
        && work.workspace_id == crate::types::agent_home_workspace_id(&state.id)
        && work.created_at > confirmed_at
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryQueueAdmission {
    Ordinary,
    Hold,
    IsolatedOperator,
    AgentHomeWork,
    /// Candidate only; the captured Task and WorkItem must prove ownership.
    AgentHomeTask,
}

impl RecoveryQueueAdmission {
    pub(super) fn requires_agent_home_work(self) -> bool {
        matches!(self, Self::AgentHomeWork | Self::AgentHomeTask)
    }
}

pub(super) fn recovery_queue_admission(
    state: &AgentState,
    message: &crate::types::MessageEnvelope,
    entry: &crate::types::QueueEntryRecord,
) -> RecoveryQueueAdmission {
    use crate::types::{AdmissionContext, AuthorityClass, MessageKind, MessageOrigin};
    use RecoveryQueueAdmission::*;

    if state.projection_recovery_pause.is_none() {
        return Ordinary;
    }
    let Some(confirmed_at) = confirmed_agent_home(state).and_then(|p| p.agent_home_confirmed_at)
    else {
        return Hold;
    };
    if entry.agent_id != state.id
        || entry.message_id != message.id
        || message.agent_id != state.id
        || entry.created_at <= confirmed_at
        || message.created_at <= confirmed_at
    {
        return Hold;
    }
    // An operator prompt is a fresh control conversation, not an implicit
    // approval to reenter a wait or the WorkItem in focus.
    if entry.status == crate::types::QueueEntryStatus::Queued
        && message.kind == MessageKind::OperatorPrompt
        && message.authority_class == AuthorityClass::OperatorInstruction
        && matches!(message.origin, MessageOrigin::Operator { .. })
        && matches!(
            message.admission_context,
            Some(
                AdmissionContext::ControlAuthenticated
                    | AdmissionContext::OperatorTransportAuthenticated
                    | AdmissionContext::LocalProcess
            )
        )
        && message.work_item_id.is_none()
        && message.task_id.is_none()
        && message.turn_id.is_none()
    {
        return IsolatedOperator;
    }
    if message.kind == MessageKind::TaskResult
        && message.authority_class == AuthorityClass::RuntimeInstruction
        && message.admission_context == Some(AdmissionContext::RuntimeOwned)
        && message.work_item_id.is_some()
        && matches!(&message.origin, MessageOrigin::Task { task_id }
            if message.task_id.as_ref() == Some(task_id))
    {
        return AgentHomeTask;
    }
    if message.work_item_id.is_some()
        && message.task_id.is_none()
        && (message.is_runtime_owned_internal_followup()
            || (message.kind == MessageKind::SystemTick
                && message.admission_context == Some(AdmissionContext::RuntimeOwned)
                && matches!(message.origin, MessageOrigin::System { .. })))
        && !matches!(message.origin, MessageOrigin::Task { .. })
    {
        return AgentHomeWork;
    }
    Hold
}

pub(super) fn is_new_agent_home_task(
    state: &AgentState,
    message: &crate::types::MessageEnvelope,
    task: &crate::types::TaskRecord,
    work: &crate::types::WorkItemRecord,
) -> bool {
    let Some(confirmed_at) = confirmed_agent_home(state).and_then(|p| p.agent_home_confirmed_at)
    else {
        return false;
    };
    // QueueEntryRecord names the canonical envelope; the WorkItem binding
    // comes from that envelope, not from focus or a derived delivery.
    task.agent_id == state.id
        && message.task_id.as_deref() == Some(task.id.as_str())
        && task.work_item_id.as_deref() == Some(work.id.as_str())
        && message.work_item_id == task.work_item_id
        && task.created_at > confirmed_at
        && is_new_agent_home_work(state, work)
}

pub(crate) fn has_execution_in_flight(state: &AgentState) -> bool {
    // Settling a run can retain its turn and execution binding for history.
    // Open attempts and other durable live work are checked separately.
    state.current_run_id.is_some()
}

fn has_live_execution_for_holder(runtime: &RuntimeHandle, agent_id: &str) -> bool {
    let Some(bridge) = runtime.inner.host_bridge.as_ref() else {
        return false;
    };
    let Ok(observations) = bridge.live_execution_observations() else {
        return false;
    };
    let incarnation = runtime.inner.identity_incarnation;
    observations.iter().any(|obs| {
        obs.holder_agent_id == agent_id
            && obs
                .holder_incarnation
                .is_none_or(|holder_inc| holder_inc == incarnation)
    })
}

/// Shared claim gate for cold wakes and loaded dispatch. See the module docs
/// for the decision contract.
pub(crate) async fn claim_projection_gate(
    runtime: &RuntimeHandle,
    state: &AgentState,
) -> Result<ProjectionGateDecision> {
    match state_preflight(state) {
        ProjectionPreflight::Proceed => return Ok(ProjectionGateDecision::Proceed),
        ProjectionPreflight::Blocked { reason, detail } => {
            return Ok(ProjectionGateDecision::Blocked { reason, detail });
        }
        ProjectionPreflight::WorktreeRoot => {}
    }
    let entry = state
        .active_workspace_entry
        .as_ref()
        .expect("preflight verified a worktree root entry");
    let root = runtime
        .inner
        .runtime_db
        .execution_root_entries()
        .get(&entry.execution_root_id)?;
    let blocked = |reason, error: Option<String>| ProjectionGateDecision::Blocked {
        reason,
        detail: json!({
            "agent_id": state.id,
            "execution_root_id": entry.execution_root_id,
            "error": error,
        }),
    };
    if let Some(root) = root.as_ref() {
        if root.workspace_id != entry.workspace_id
            || root.root_kind != entry.projection_kind
            || root.filesystem_path != entry.execution_root
        {
            return Ok(blocked("active_projection_registry_mismatch", None));
        }
    }
    match std::fs::symlink_metadata(&entry.execution_root) {
        Ok(_) => {
            if root.is_none() {
                return Ok(blocked("root_registry_missing", None));
            }
            // Agent lifecycle is decoupled from linked worktree availability:
            // replaced directories, non-directory paths, removed-but-occupied
            // paths, unreadable subdirectories, and generation mismatches do
            // not block wake/conversation or trigger automatic workspace
            // mutations. Project commands targeting the unavailable root are
            // rejected explicitly at execution time with last-known metadata.
            Ok(ProjectionGateDecision::Proceed)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match super::worktree_evidence::ordinary_directory_classified(&entry.execution_root) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    if root.is_none() {
                        return Ok(blocked("root_registry_missing", None));
                    }
                    return Ok(ProjectionGateDecision::Proceed);
                }
                Err(super::worktree_evidence::PathProbeError::PermissionDenied(detail)) => {
                    return Ok(blocked("projection_path_permission_denied", Some(detail)));
                }
                Err(error) => {
                    return Ok(blocked(
                        "projection_path_unreadable",
                        Some(error.to_string()),
                    ));
                }
            }
            if has_execution_in_flight(state) || has_live_execution_for_holder(runtime, &state.id) {
                return Ok(blocked("in_flight_business", None));
            }
            let Some(root) = root else {
                return Ok(blocked("root_registry_missing", None));
            };
            use crate::runtime_db::projection_recovery::{
                active_root_occupancies, persisted_business_blocker,
            };
            let (business, occupancies) = runtime.inner.runtime_db.with_read(|connection| {
                Ok((
                    persisted_business_blocker(connection, &state.id)?,
                    active_root_occupancies(connection, &entry.execution_root_id)?,
                ))
            })?;
            if let Some(reason) = business {
                return Ok(blocked(reason, None));
            }
            if let Err(error) = checked_agent_home(runtime.inner.storage.data_dir(), &state.id) {
                return Ok(blocked(
                    "projection_agent_home_unavailable",
                    Some(error.to_string()),
                ));
            }
            let workspace = runtime
                .inner
                .runtime_db
                .agent_workspace_registry_entries(state)?
                .into_iter()
                .find(|workspace| workspace.workspace_id == entry.workspace_id);
            let unavailable_reason = match workspace.clone() {
                Some(workspace)
                    if super::worktree_evidence::has_registered_repository_identity(&root) =>
                {
                    let root_snapshot = root.clone();
                    let probe = tokio::task::spawn_blocking(move || {
                        super::worktree_evidence::probe_worktree(&workspace, &root_snapshot)
                    })
                    .await
                    .ok();
                    match probe {
                        Some(super::worktree_evidence::WorktreeProbe::Moved { .. }) => {
                            "worktree_moved".to_string()
                        }
                        Some(super::worktree_evidence::WorktreeProbe::PathAbsentGitListed {
                            ..
                        }) => "directory_missing_lingering_git_record".to_string(),
                        Some(super::worktree_evidence::WorktreeProbe::PermissionDenied {
                            ..
                        }) => "directory_missing_permission_denied".to_string(),
                        Some(
                            super::worktree_evidence::WorktreeProbe::MountOrRepositoryUncertain {
                                ..
                            },
                        ) => "directory_missing_repository_uncertain".to_string(),
                        Some(super::worktree_evidence::WorktreeProbe::GitProbeFailed {
                            ..
                        }) => "directory_missing_git_probe_failed".to_string(),
                        _ => "directory_missing".to_string(),
                    }
                }
                Some(workspace) => {
                    let root_snapshot = root.clone();
                    let lingering = tokio::task::spawn_blocking(move || {
                        super::worktree_evidence::inventory_lists_registered_root(
                            &workspace,
                            &root_snapshot,
                        )
                    })
                    .await
                    .ok()
                    .and_then(|result| result.ok())
                    .unwrap_or(false);
                    if lingering {
                        "directory_missing_lingering_git_record".to_string()
                    } else {
                        "directory_missing".to_string()
                    }
                }
                None => "directory_missing".to_string(),
            };
            let last_known_repo = workspace
                .as_ref()
                .map(|ws| ws.workspace_anchor.clone())
                .or_else(|| Some(entry.workspace_anchor.clone()));
            let last_known_branch = last_known_branch_for(state, entry, Some(&root));
            let last_known_head_commit = last_known_head_commit_for(Some(&root));
            Ok(ProjectionGateDecision::Recover(RecoveredProjection {
                workspace_id: entry.workspace_id.clone(),
                execution_root_id: entry.execution_root_id.clone(),
                execution_root: entry.execution_root.clone(),
                occupancies,
                last_known_repo,
                last_known_branch,
                last_known_head_commit,
                unavailable_reason,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(blocked(
            "projection_path_permission_denied",
            Some(error.to_string()),
        )),
        Err(error) => Ok(blocked(
            "projection_path_unreadable",
            Some(error.to_string()),
        )),
    }
}

pub(crate) fn last_known_branch_for(
    state: &AgentState,
    entry: &crate::types::ActiveWorkspaceEntry,
    root: Option<&ExecutionRootEntry>,
) -> Option<String> {
    root.and_then(|root| root.worktree.as_ref())
        .and_then(|tree| {
            tree.branch.clone().or_else(|| {
                tree.branch_ref
                    .as_deref()
                    .and_then(|branch_ref| branch_ref.strip_prefix("refs/heads/"))
                    .map(str::to_owned)
            })
        })
        .or_else(|| match entry.projection_metadata.as_ref() {
            Some(crate::types::WorkspaceProjectionMetadata::ManagedWorktree(meta)) => {
                Some(meta.worktree_branch.clone())
            }
            _ => None,
        })
        .or_else(|| {
            state
                .worktree_session
                .as_ref()
                .map(|session| session.worktree_branch.clone())
        })
}

pub(crate) fn last_known_head_commit_for(root: Option<&ExecutionRootEntry>) -> Option<String> {
    root.and_then(|root| root.worktree.as_ref())
        .and_then(|tree| {
            tree.head_commit
                .clone()
                .or_else(|| tree.resolved_base_commit.clone())
        })
}

pub(crate) fn checked_agent_home(
    data_dir: &Path,
    agent_id: &str,
) -> Result<crate::types::ActiveWorkspaceEntry> {
    let home = super::workspace::canonical_agent_home_active_entry(
        data_dir,
        agent_id,
        WorkspaceAccessMode::ExclusiveWrite,
    )?;
    std::fs::read_dir(&home.cwd).context("AgentHome is not readable")?;
    Ok(home)
}

/// Build the AgentHome posture without changing queue admission.
pub(crate) fn build_agent_home_recovery_state(
    state: &AgentState,
    data_dir: &Path,
    evidence: &RecoveredProjection,
) -> Result<AgentState> {
    let mut next = state.clone();
    next.worktree_session = None;
    next.active_workspace_entry = Some(checked_agent_home(data_dir, &state.id)?);
    next.projection_dispatch_block = None;
    next.projection_recovery_notice = Some(Box::new(ProjectionRecoveryNotice {
        old_execution_root_id: evidence.execution_root_id.clone(),
        old_execution_root: evidence.execution_root.clone(),
        old_workspace_id: Some(evidence.workspace_id.clone()),
        last_known_repo: evidence.last_known_repo.clone(),
        last_known_branch: evidence.last_known_branch.clone(),
        last_known_head_commit: evidence.last_known_head_commit.clone(),
        unavailable_reason: Some(evidence.unavailable_reason.clone()),
    }));
    Ok(next)
}

/// Commit the AgentHome recovery. One transaction: expected-state guard,
/// root-still-absent recheck, agent state swap, this holder's matching
/// occupancy release, and the audit trail.
pub(super) async fn recover_to_agent_home(
    runtime: &RuntimeHandle,
    guard: &mut super::state_mutation::RuntimeMutation,
    state: &AgentState,
    evidence: &RecoveredProjection,
) -> Result<()> {
    anyhow::ensure!(
        guard.current_run_abort.is_none(),
        "projection recovery cannot run while a resident run is in flight"
    );
    let _checkout_admission = if let Some(bridge) = runtime.inner.host_bridge.as_ref() {
        Some(bridge.enter_checkout_admission(
            &crate::host_registry::CheckoutFenceTarget::from_root_id_and_path(
                &evidence.execution_root_id,
                &evidence.execution_root,
            ),
        )?)
    } else {
        None
    };
    anyhow::ensure!(
        !has_live_execution_for_holder(runtime, &state.id),
        "in_flight_business"
    );
    let data_dir = runtime.inner.storage.data_dir().to_path_buf();
    let command = crate::runtime_db::projection_recovery::ProjectionRecoveryCommand {
        agent_id: state.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        expected_agent_state: Box::new(state.clone()),
        old_execution_root_id: evidence.execution_root_id.clone(),
        expected_occupancies: evidence.occupancies.clone(),
        data_dir,
        unavailable_reason: Some(evidence.unavailable_reason.clone()),
        audit_event: crate::types::AuditEvent::legacy(
            "projection_recovered_to_agent_home",
            json!({
                "agent_id": state.id,
                "old_workspace_id": evidence.workspace_id,
                "old_execution_root_id": evidence.execution_root_id,
                "old_execution_root": evidence.execution_root.display().to_string(),
                "last_known_repo": evidence.last_known_repo.as_ref().map(|p| p.display().to_string()),
                "last_known_branch": evidence.last_known_branch,
                "last_known_head_commit": evidence.last_known_head_commit,
                "unavailable_reason": evidence.unavailable_reason,
                "reason": PROJECTION_RECOVERY_PAUSE_REASON,
            }),
        ),
    };
    let db = runtime.inner.runtime_db.clone();
    let commit = guard
        .commit_transition(crate::ids::audit_event_id(), move |_| {
            db.commit_projection_recovery(&command)
        })
        .await?;
    runtime.apply_transition_commit(commit).await;
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
