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
        Ok(metadata) if metadata.is_dir() => {
            if root.as_ref().is_some_and(|root| root.removed_at.is_some()) {
                return Ok(blocked("root_present_but_registered_removed", None));
            }
            if !entry.cwd.starts_with(&entry.execution_root)
                || std::fs::read_dir(&entry.cwd).is_err()
            {
                return Ok(blocked("projection_cwd_unreadable", None));
            }
            // Legacy live projections did not record generation evidence.
            if root
                .as_ref()
                .and_then(|root| root.worktree.as_ref())
                .and_then(|worktree| worktree.generation.as_ref())
                .is_none()
            {
                return Ok(ProjectionGateDecision::Proceed);
            }
            check_live_git_evidence(runtime, state, entry, root).await
        }
        Ok(_) => Ok(blocked("projection_path_not_directory", None)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if has_execution_in_flight(state) {
                return Ok(blocked("in_flight_business", None));
            }
            if root.is_none() {
                return Ok(blocked("root_registry_missing", None));
            }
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
            Ok(ProjectionGateDecision::Recover(RecoveredProjection {
                workspace_id: entry.workspace_id.clone(),
                execution_root_id: entry.execution_root_id.clone(),
                execution_root: entry.execution_root.clone(),
                occupancies,
            }))
        }
        Err(error) => Ok(blocked(
            "projection_path_unreadable",
            Some(error.to_string()),
        )),
    }
}

async fn check_live_git_evidence(
    runtime: &RuntimeHandle,
    state: &AgentState,
    entry: &crate::types::ActiveWorkspaceEntry,
    root: Option<ExecutionRootEntry>,
) -> Result<ProjectionGateDecision> {
    let runtime_db = &runtime.inner.runtime_db;
    let workspace: Option<WorkspaceEntry> = runtime_db
        .agent_workspace_registry_entries(state)?
        .into_iter()
        .find(|workspace| workspace.workspace_id == entry.workspace_id);
    let Some(workspace) = workspace else {
        return Ok(ProjectionGateDecision::Blocked {
            reason: "workspace_registry_missing",
            detail: json!({
                "agent_id": state.id,
                "workspace_id": entry.workspace_id,
            }),
        });
    };
    let Some(root) = root else {
        return Ok(ProjectionGateDecision::Blocked {
            reason: "root_registry_missing",
            detail: json!({
                "agent_id": state.id,
                "execution_root_id": entry.execution_root_id,
            }),
        });
    };
    // Fresh filesystem and Git evidence runs off the async reactor.
    let evidence = tokio::task::spawn_blocking(move || {
        super::worktree_evidence::verify_live_generation(&workspace, &root)
    })
    .await
    .context("projection evidence worker failed")
    .and_then(|result| result);
    match evidence {
        Ok(()) => Ok(ProjectionGateDecision::Proceed),
        Err(error) => Ok(ProjectionGateDecision::Blocked {
            reason: "live_generation_unconfirmed",
            detail: json!({
                "agent_id": state.id,
                "execution_root_id": entry.execution_root_id,
                "error": error.to_string(),
            }),
        }),
    }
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
    let data_dir = runtime.inner.storage.data_dir().to_path_buf();
    let command = crate::runtime_db::projection_recovery::ProjectionRecoveryCommand {
        agent_id: state.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        expected_agent_state: Box::new(state.clone()),
        old_execution_root_id: evidence.execution_root_id.clone(),
        expected_occupancies: evidence.occupancies.clone(),
        data_dir,
        audit_event: crate::types::AuditEvent::legacy(
            "projection_recovered_to_agent_home",
            json!({
                "agent_id": state.id,
                "old_workspace_id": evidence.workspace_id,
                "old_execution_root_id": evidence.execution_root_id,
                "old_execution_root": evidence.execution_root.display().to_string(),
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
mod tests {
    use super::*;
    use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
    use crate::types::{ActiveWorkspaceEntry, WorktreeSession};
    use std::path::PathBuf;

    fn worktree_state(agent_id: &str) -> AgentState {
        let mut state = AgentState::new(agent_id);
        state.status = crate::types::AgentStatus::AwakeIdle;
        state.active_workspace_entry = Some(ActiveWorkspaceEntry {
            workspace_id: "ws-1".into(),
            workspace_anchor: PathBuf::from("/tmp/holon-ws-anchor"),
            execution_root_id: "git_worktree_root:ws-1:/tmp/holon-root".into(),
            execution_root: PathBuf::from("/tmp/holon-root"),
            projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            cwd: PathBuf::from("/tmp/holon-root"),
            occupancy_id: Some("occupancy-1".into()),
            projection_metadata: None,
        });
        state.worktree_session = Some(WorktreeSession {
            original_cwd: PathBuf::from("/tmp/holon-root"),
            original_branch: "main".into(),
            worktree_path: PathBuf::from("/tmp/holon-root"),
            worktree_branch: "issue-5080".into(),
        });
        state
    }

    use chrono::Utc;

    fn existing_paused_home(
        state: &AgentState,
        data_dir: &Path,
        paused_at: chrono::DateTime<Utc>,
    ) -> AgentState {
        let old = state.active_workspace_entry.as_ref().unwrap();
        let mut next = state.clone();
        next.worktree_session = None;
        next.active_workspace_entry = Some(checked_agent_home(data_dir, &state.id).unwrap());
        next.projection_recovery_pause = Some(ProjectionRecoveryPause {
            old_workspace_id: old.workspace_id.clone(),
            old_execution_root_id: old.execution_root_id.clone(),
            reason: PROJECTION_RECOVERY_PAUSE_REASON.into(),
            paused_at,
            agent_home_confirmed_at: None,
        });
        next
    }

    use crate::provider::{
        AgentProvider, ConversationMessage, ProviderTurnRequest, ProviderTurnResponse, StubProvider,
    };
    use std::sync::Arc;

    #[derive(Default)]
    struct RecoveryFixtureProvider {
        prompts: tokio::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl AgentProvider for RecoveryFixtureProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let mut context: Vec<_> = request
                .prompt_frame
                .context_blocks
                .iter()
                .map(|block| block.text.as_str())
                .collect();
            for message in &request.conversation {
                match message {
                    ConversationMessage::UserText(text) => context.push(text),
                    ConversationMessage::UserBlocks(blocks) => {
                        context.extend(blocks.iter().map(|block| block.text.as_str()));
                    }
                    _ => {}
                }
            }
            self.prompts.lock().await.push(context.join("\n"));
            StubProvider::new("fixture response")
                .complete_turn(request)
                .await
        }

        fn configured_model_refs(&self) -> Vec<String> {
            StubProvider::new("").configured_model_refs()
        }
    }

    fn open_fixture_runtime(
        home: &Path,
        workspace: &WorkspaceEntry,
        provider: Arc<dyn AgentProvider>,
    ) -> Result<RuntimeHandle> {
        use crate::runtime::tests::support::context_config;

        RuntimeHandle::new(
            "recovery-gate",
            home.join("agent"),
            workspace.clone(),
            String::new(),
            provider,
            "recovery-gate".into(),
            context_config(),
        )
    }

    fn fixture_git(repo: &Path, args: &[&str]) -> Result<()> {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    async fn fixture_with_worktree(
        home: &Path,
    ) -> Result<(RuntimeHandle, WorkspaceEntry, PathBuf)> {
        use crate::runtime::workspace_control::ExistingWorktreePolicy;

        let repo = home.canonicalize()?.join("repo");
        std::fs::create_dir(&repo)?;
        let git = |args: &[&str]| fixture_git(&repo, args);
        git(&["init", "--quiet"])?;
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ])?;
        let workspace = WorkspaceEntry::new("fixture", repo.clone(), None);
        let runtime = open_fixture_runtime(
            home,
            &workspace,
            Arc::new(StubProvider::new("fixture response")),
        )?;
        let checkout = repo.with_file_name("checkout");
        let path = checkout.to_str().context("fixture checkout path")?;
        runtime
            .create_worktree_for_workspace(
                &workspace.workspace_id,
                "gate-fixture",
                "HEAD",
                None,
                true,
                ExistingWorktreePolicy::Error,
                Some(path),
            )
            .await?;
        Ok((runtime, workspace, checkout))
    }

    fn fixture_prompt(text: &str) -> crate::types::MessageEnvelope {
        use crate::types::{
            AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        };

        MessageEnvelope::new(
            "recovery-gate",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        )
    }

    #[tokio::test]
    async fn live_worktree_dispatches_with_background_task_but_missing_root_waits_for_settlement(
    ) -> Result<()> {
        use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
        use crate::types::{Priority, QueueEntryStatus, TaskKind, TaskRecord, TaskStatus};

        let home = tempfile::tempdir()?;
        let (runtime, workspace, checkout) = fixture_with_worktree(home.path()).await?;
        let held = runtime.enqueue(fixture_prompt("Old project input")).await?;
        let state = runtime.agent_state().await?;
        assert_eq!(state.pending, 1);
        let active = state.active_workspace_entry.as_ref().unwrap();
        assert_eq!(active.execution_root, checkout);
        let db = &runtime.inner.runtime_db;
        let mut task = TaskRecord {
            id: crate::ids::task_id(),
            agent_id: state.id.clone(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: runtime.now(),
            updated_at: runtime.now(),
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        };
        crate::runtime_db::repositories::upsert_task_for_fixture(db, &task)?;
        assert!(matches!(
            claim_projection_gate(&runtime, &state).await?,
            ProjectionGateDecision::Proceed
        ));

        fixture_git(
            &workspace.workspace_anchor,
            &[
                "worktree",
                "remove",
                checkout.to_str().context("fixture checkout path")?,
            ],
        )?;
        let mut root = db
            .execution_root_entries()
            .get(&active.execution_root_id)?
            .context("fixture worktree registration")?;
        let metadata = root
            .worktree
            .as_mut()
            .context("fixture worktree metadata")?;
        metadata.generation = None;
        metadata.git_common_dir = None;
        db.execution_root_entries().upsert(&root)?;
        assert!(super::super::worktree_evidence::require_double_absent(&workspace, &root).is_err());
        db.queue_entries().upsert(&crate::types::QueueEntryRecord {
            message_id: "historical-interjection".into(),
            agent_id: state.id.clone(),
            priority: Priority::Interject,
            status: QueueEntryStatus::Interjected,
            created_at: runtime.now(),
            updated_at: runtime.now(),
        })?;
        assert!(matches!(
            claim_projection_gate(&runtime, &state).await?,
            ProjectionGateDecision::Blocked {
                reason: "in_flight_business",
                ..
            }
        ));
        let scheduler = SchedulerDecisionExecutor::new(&runtime);
        assert!(matches!(
            scheduler.poll().await?,
            RunLoopPoll::AuthorityBlocked
        ));
        let blocked = runtime.agent_state().await?;
        assert_eq!(blocked.active_workspace_entry, state.active_workspace_entry);
        let blocker = blocked.projection_dispatch_block.unwrap();
        assert_eq!(blocker.reason, "in_flight_business");
        assert!(matches!(
            scheduler.poll().await?,
            RunLoopPoll::AuthorityBlocked
        ));
        assert_eq!(
            runtime.agent_state().await?.projection_dispatch_block,
            Some(blocker)
        );
        assert_eq!(
            db.queue_entries().latest(&held.id)?.unwrap().status,
            QueueEntryStatus::Queued
        );

        task.status = TaskStatus::Completed;
        crate::runtime_db::repositories::upsert_task_for_fixture(db, &task)?;
        assert!(matches!(
            claim_projection_gate(&runtime, &state).await?,
            ProjectionGateDecision::Recover(_)
        ));
        {
            // A loaded runtime can retain a run ID after its handle vanishes.
            let mut guard = runtime.begin_mutation().await?;
            guard.state.current_run_id = Some(crate::ids::run_id());
            guard.persist_state(&runtime.inner.storage).await?;
        }
        let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
            anyhow::bail!("expected original input to dispatch without confirmation");
        };
        assert_eq!(scheduled.message.id, held.id);
        let recovered = &scheduled.running_state;
        let entry = recovered.active_workspace_entry.as_ref().unwrap();
        assert_eq!(entry.workspace_id, format!("agent_home:{}", state.id));
        assert_eq!(entry.cwd, runtime.inner.storage.data_dir());
        assert!(recovered.worktree_session.is_none());
        assert!(recovered.projection_dispatch_block.is_none());
        assert!(recovered.projection_recovery_pause.is_none());
        assert_eq!(
            recovered
                .projection_recovery_notice
                .as_ref()
                .unwrap()
                .old_execution_root,
            checkout
        );
        assert_eq!(
            db.queue_entries().latest(&held.id)?.unwrap().status,
            QueueEntryStatus::Dequeued
        );
        assert_eq!(
            db.execution_root_entries().get(&active.execution_root_id)?,
            Some(root)
        );
        Ok(())
    }

    #[test]
    fn preflight_blocks_on_durable_pause_marker() {
        let mut state = worktree_state("agent-a");
        state.projection_recovery_pause = Some(ProjectionRecoveryPause {
            old_workspace_id: "ws-1".into(),
            old_execution_root_id: "root-1".into(),
            reason: PROJECTION_RECOVERY_PAUSE_REASON.into(),
            paused_at: Utc::now(),
            agent_home_confirmed_at: None,
        });
        match state_preflight(&state) {
            ProjectionPreflight::Blocked { reason, .. } => {
                assert_eq!(reason, "projection_recovery_pause");
            }
            ProjectionPreflight::Proceed => panic!("expected block, got Proceed"),
            ProjectionPreflight::WorktreeRoot => panic!("expected block, got WorktreeRoot"),
        }
    }

    #[tokio::test]
    async fn missing_root_recovery_preserves_original_queue_across_restarts() -> Result<()> {
        use super::super::scheduler_executor::{RunLoopPoll, SchedulerDecisionExecutor};
        use super::super::{workspace_control::WorkspaceSwitchTarget, LoopControlOptions};
        use crate::types::{Priority, QueueEntryRecord, QueueEntryStatus};

        for (count, restart_after_commit) in [(3, false), (1, true)] {
            let home = tempfile::tempdir()?;
            let (runtime, workspace, checkout) = fixture_with_worktree(home.path()).await?;
            let mut messages = Vec::new();
            for text in [
                "Original assignment now obsolete",
                "Second input",
                "Third input",
            ]
            .into_iter()
            .take(count)
            {
                messages.push(runtime.enqueue(fixture_prompt(text)).await?);
            }
            let state = runtime.agent_state().await?;
            let root_id = &state
                .active_workspace_entry
                .as_ref()
                .unwrap()
                .execution_root_id;
            let db = &runtime.inner.runtime_db;
            let mut root = db
                .execution_root_entries()
                .get(root_id)?
                .context("fixture root")?;
            let metadata = root.worktree.as_mut().context("fixture metadata")?;
            metadata.generation = None;
            metadata.git_common_dir = None;
            db.execution_root_entries().upsert(&root)?;
            db.queue_entries().upsert(&QueueEntryRecord {
                message_id: "historical-interjection".into(),
                agent_id: state.id.clone(),
                priority: Priority::Interject,
                status: QueueEntryStatus::Interjected,
                created_at: runtime.now(),
                updated_at: runtime.now(),
            })?;
            fixture_git(
                &workspace.workspace_anchor,
                &[
                    "worktree",
                    "remove",
                    checkout.to_str().context("fixture path")?,
                ],
            )?;
            if restart_after_commit {
                let mut guard = runtime.begin_mutation().await?;
                let expected = guard.state.clone();
                let ProjectionGateDecision::Recover(evidence) =
                    claim_projection_gate(&runtime, &expected).await?
                else {
                    anyhow::bail!("fixture cannot recover before restart");
                };
                recover_to_agent_home(&runtime, &mut guard, &expected, &evidence).await?;
                for message in &messages {
                    assert_eq!(
                        db.queue_entries().latest(&message.id)?.unwrap().status,
                        QueueEntryStatus::Queued
                    );
                }
            }
            drop(runtime);

            let provider = Arc::new(RecoveryFixtureProvider::default());
            let runtime = open_fixture_runtime(home.path(), &workspace, provider.clone())?;
            runtime.bootstrap_with_startup_observation(None).await?;
            let scheduler = SchedulerDecisionExecutor::new(&runtime);
            // Expect original IDs, never a replay or replacement.
            for (index, expected) in messages.iter().enumerate() {
                let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
                    anyhow::bail!("original input {index} did not dispatch after restart");
                };
                assert_eq!(scheduled.message.id, expected.id);
                let running = &scheduled.running_state;
                let active = running.active_workspace_entry.as_ref().unwrap();
                assert_eq!(
                    active.workspace_id,
                    crate::types::agent_home_workspace_id(&state.id)
                );
                assert_eq!(active.cwd, runtime.inner.storage.data_dir());
                assert_eq!(
                    running
                        .projection_recovery_notice
                        .as_ref()
                        .unwrap()
                        .old_execution_root,
                    checkout
                );
                runtime
                    .process_scheduled_interactive_message_for_test(
                        scheduled,
                        LoopControlOptions {
                            max_tool_rounds: None,
                        },
                    )
                    .await?;
                if index == 0 {
                    let prompts = provider.prompts.lock().await;
                    let prompt = prompts
                        .first()
                        .context("provider did not receive a prompt")?;
                    assert!(prompt.contains("Original assignment now obsolete"));
                    assert!(prompt.contains("holon workspace switch"));
                    assert!(prompt.contains(&checkout.display().to_string()));
                    assert!(prompt.contains("now in your AgentHome"));
                }
            }
            assert!(matches!(scheduler.poll().await?, RunLoopPoll::Idle));
            assert_eq!(provider.prompts.lock().await.len(), count);
            let db = &runtime.inner.runtime_db;
            for message in &messages {
                assert_eq!(
                    db.queue_entries().latest(&message.id)?.unwrap().status,
                    QueueEntryStatus::Processed
                );
            }
            let fresh = runtime
                .enqueue(fixture_prompt("New input after recovery"))
                .await?;
            let RunLoopPoll::Message(scheduled) = scheduler.poll().await? else {
                anyhow::bail!("new input did not dispatch after restart");
            };
            assert_eq!(scheduled.message.id, fresh.id);
            runtime
                .process_scheduled_interactive_message_for_test(
                    scheduled,
                    LoopControlOptions {
                        max_tool_rounds: None,
                    },
                )
                .await?;
            assert_eq!(
                db.queue_entries().latest(&fresh.id)?.unwrap().status,
                QueueEntryStatus::Processed
            );
            runtime
                .switch_workspace_target(
                    WorkspaceSwitchTarget::WorkspaceId(workspace.workspace_id.clone()),
                    None,
                )
                .await?;
            let switched = runtime.agent_state().await?;
            assert_eq!(
                switched.active_workspace_entry.unwrap().workspace_id,
                workspace.workspace_id
            );
            assert!(switched.projection_recovery_notice.is_none());
            assert_eq!(db.execution_root_entries().get(root_id)?, Some(root));
            assert!(!checkout.try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn agent_home_confirmation_only_releases_provably_local_work() {
        use crate::types::{
            AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
            MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus,
            WorkItemRecord, WorkItemState,
        };
        use RecoveryQueueAdmission::*;

        let old = worktree_state("agent-a");
        let temp = tempfile::tempdir().unwrap();
        let paused_at = Utc::now();
        let confirmed_at = paused_at + chrono::TimeDelta::seconds(1);
        let mut state = existing_paused_home(&old, temp.path(), paused_at);
        let mut prompt = MessageEnvelope::new(
            "agent-a",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "Inspect workspace state".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        prompt.created_at = confirmed_at + chrono::TimeDelta::seconds(1);
        let mut entry = QueueEntryRecord {
            message_id: prompt.id.clone(),
            agent_id: "agent-a".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: prompt.created_at,
            updated_at: prompt.created_at,
        };
        assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
        state
            .projection_recovery_pause
            .as_mut()
            .unwrap()
            .agent_home_confirmed_at = Some(confirmed_at);
        assert!(matches!(
            state_preflight(&state),
            ProjectionPreflight::Proceed
        ));
        assert_eq!(
            recovery_queue_admission(&state, &prompt, &entry),
            IsolatedOperator
        );
        prompt.work_item_id = Some("old-work".into());
        assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
        prompt.work_item_id = None;
        prompt.admission_context = Some(AdmissionContext::PublicUnauthenticated);
        assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);
        prompt.admission_context = Some(AdmissionContext::ControlAuthenticated);
        entry.created_at = paused_at;
        assert_eq!(recovery_queue_admission(&state, &prompt, &entry), Hold);

        let mut work =
            WorkItemRecord::new("agent-a", "agent-local maintenance", WorkItemState::Open);
        work.workspace_id = old
            .active_workspace_entry
            .as_ref()
            .unwrap()
            .workspace_id
            .clone();
        work.created_at = prompt.created_at;
        assert!(!is_new_agent_home_work(&state, &work));
        work.workspace_id = crate::types::agent_home_workspace_id("agent-a");
        work.created_at = paused_at;
        assert!(!is_new_agent_home_work(&state, &work));
        work.created_at = prompt.created_at;
        assert!(is_new_agent_home_work(&state, &work));
        let mut tick = MessageEnvelope::new(
            "agent-a",
            MessageKind::SystemTick,
            MessageOrigin::System {
                subsystem: "work_queue".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "Continue agent-local work".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        tick.work_item_id = Some(work.id);
        tick.created_at = prompt.created_at;
        entry.message_id = tick.id.clone();
        entry.created_at = tick.created_at;
        assert_eq!(
            recovery_queue_admission(&state, &tick, &entry),
            AgentHomeWork
        );

        state.active_workspace_entry = old.active_workspace_entry;
        assert_eq!(recovery_queue_admission(&state, &tick, &entry), Hold);
        state.projection_recovery_pause = None;
        assert_eq!(recovery_queue_admission(&state, &tick, &entry), Ordinary);
    }

    #[test]
    fn agent_home_task_result_requires_post_confirmation_task_and_work_binding() {
        use crate::types::{
            AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
            MessageKind, MessageOrigin, Priority, QueueEntryRecord, QueueEntryStatus, TaskKind,
            TaskRecord, TaskStatus, WorkItemRecord, WorkItemState,
        };
        use RecoveryQueueAdmission::*;

        let old = worktree_state("agent-a");
        let home = tempfile::tempdir().unwrap();
        let confirmed_at = Utc::now();
        let fresh = confirmed_at + chrono::TimeDelta::seconds(1);
        let mut state = existing_paused_home(&old, home.path(), confirmed_at);
        let mut work = WorkItemRecord::new("agent-a", "AgentHome work", WorkItemState::Open);
        work.workspace_id = crate::types::agent_home_workspace_id("agent-a");
        work.created_at = fresh;
        let task = TaskRecord {
            id: "task-a".into(),
            agent_id: "agent-a".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: fresh,
            updated_at: fresh,
            parent_message_id: None,
            work_item_id: Some(work.id.clone()),
            summary: None,
            detail: None,
            recovery: None,
        };
        let mut message = MessageEnvelope::new(
            "agent-a",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "Task completed".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::TaskRejoin,
            AdmissionContext::RuntimeOwned,
        );
        message.created_at = fresh;
        message.task_id = Some(task.id.clone());
        message.work_item_id = Some(work.id.clone());
        let entry = QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: "agent-a".into(),
            priority: Priority::Next,
            status: QueueEntryStatus::Queued,
            created_at: fresh,
            updated_at: fresh,
        };

        assert_eq!(recovery_queue_admission(&state, &message, &entry), Hold);
        state
            .projection_recovery_pause
            .as_mut()
            .unwrap()
            .agent_home_confirmed_at = Some(confirmed_at);
        assert_eq!(
            recovery_queue_admission(&state, &message, &entry),
            AgentHomeTask
        );
        assert!(is_new_agent_home_task(&state, &message, &task, &work));

        for held_task in [
            TaskRecord {
                created_at: confirmed_at - chrono::TimeDelta::seconds(1),
                ..task.clone()
            },
            TaskRecord {
                work_item_id: None,
                ..task.clone()
            },
            TaskRecord {
                work_item_id: Some("other-work".into()),
                ..task.clone()
            },
            TaskRecord {
                agent_id: "agent-b".into(),
                ..task.clone()
            },
        ] {
            assert!(!is_new_agent_home_task(&state, &message, &held_task, &work));
        }
        for held_work in [
            WorkItemRecord {
                created_at: confirmed_at - chrono::TimeDelta::seconds(1),
                ..work.clone()
            },
            WorkItemRecord {
                workspace_id: old.active_workspace_entry.unwrap().workspace_id,
                ..work.clone()
            },
            WorkItemRecord {
                agent_id: "agent-b".into(),
                ..work.clone()
            },
        ] {
            assert!(!is_new_agent_home_task(&state, &message, &task, &held_work));
        }
        let mut unbound = message.clone();
        unbound.work_item_id = None;
        assert_eq!(recovery_queue_admission(&state, &unbound, &entry), Hold);
        unbound.work_item_id = Some(work.id.clone());
        unbound.task_id = Some("different-task".into());
        assert_eq!(recovery_queue_admission(&state, &unbound, &entry), Hold);
    }

    #[test]
    fn preflight_passes_non_worktree_and_distinguishes_in_flight_execution() {
        let mut home = worktree_state("agent-a");
        home.active_workspace_entry = None;
        assert!(matches!(
            state_preflight(&home),
            ProjectionPreflight::Proceed
        ));

        let mut running = worktree_state("agent-b");
        running.current_run_id = Some("run-1".into());
        assert!(has_execution_in_flight(&running));
        assert!(matches!(
            state_preflight(&running),
            ProjectionPreflight::WorktreeRoot
        ));
    }

    #[test]
    fn preflight_reaches_worktree_root_for_idle_holder() {
        assert!(matches!(
            state_preflight(&worktree_state("agent-c")),
            ProjectionPreflight::WorktreeRoot
        ));
    }

    #[test]
    fn recovery_state_swaps_projection_without_pause() {
        let state = worktree_state("agent-d");
        let evidence = RecoveredProjection {
            workspace_id: "ws-1".into(),
            execution_root_id: state
                .active_workspace_entry
                .as_ref()
                .unwrap()
                .execution_root_id
                .clone(),
            execution_root: PathBuf::from("/tmp/holon-root"),
            occupancies: Vec::new(),
        };
        let data = tempfile::tempdir().unwrap();
        let next = build_agent_home_recovery_state(&state, data.path(), &evidence).unwrap();
        assert!(next.worktree_session.is_none());
        let entry = next.active_workspace_entry.as_ref().unwrap();
        assert_eq!(
            entry.projection_kind,
            WorkspaceProjectionKind::CanonicalRoot
        );
        assert!(next.projection_recovery_pause.is_none());
        let notice = next.projection_recovery_notice.as_ref().unwrap();
        assert_eq!(notice.old_execution_root_id, evidence.execution_root_id);
        assert_eq!(notice.old_execution_root, evidence.execution_root);
        // Old tasks and posture semantics are preserved.
        assert_eq!(next.id, state.id);
        assert_eq!(next.status, state.status);
    }
}
