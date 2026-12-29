//! Host and Task fixtures shared by runtime and HTTP tests.
use std::sync::Arc;

use tempfile::{tempdir, TempDir};

use super::{resident_input_evidence::InputEvidenceScope, RuntimeHandle};
use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    runtime_db::current_query::append_qualified_event_for_fixture,
    types::{AgentState, AuditEvent, TaskRecord},
};
use anyhow::Result;

pub use crate::host::RuntimeBootstrapHold;

/// Keep the published runtime and parent tasks intact while simulating deletion
/// of the previous identity's private projections.
pub fn clear_private_projection_fixture(host: &RuntimeHost, agent_id: &str) -> Result<()> {
    host.runtime_db().transaction(|tx| {
        crate::runtime_db::projection_fixture::clear_private_projection_fixture_tx(tx, agent_id)
    })
}

pub async fn persist_task_transition(
    runtime: &RuntimeHandle,
    record: &TaskRecord,
    event_type: &'static str,
) -> anyhow::Result<()> {
    runtime.persist_task_transition(record, event_type).await
}

pub async fn host_backed_test_runtime() -> (TempDir, RuntimeHost, RuntimeHandle) {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config =
        crate::config::AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = None;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime = host.default_runtime().await.unwrap();
    (home, host, runtime)
}

#[cfg(test)]
pub(crate) async fn enter_worktree_spawn_test_project(
    home: &TempDir,
    host: &RuntimeHost,
    runtime: &RuntimeHandle,
) -> Result<std::path::PathBuf> {
    use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};

    // Worktree-mode children inherit the project, not the parent's AgentHome.
    let path = home.path().join("worktree-spawn-project");
    std::fs::create_dir(&path)?;
    let workspace = host.ensure_workspace_entry(path)?;
    runtime.attach_workspace(&workspace).await?;
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            None,
            None,
        )
        .await?;
    Ok(workspace.workspace_anchor)
}

#[cfg(test)]
pub(crate) fn register_git_worktree_cleanup_fixture(
    db: &crate::runtime_db::RuntimeDb,
    root: &std::path::Path,
    path: &std::path::Path,
    branch: &str,
) -> Result<serde_json::Value> {
    use crate::system::WorkspaceProjectionKind;
    use crate::types::{
        ExecutionRootEntry, WorkspaceEntry, WorktreeArtifactMetadata, WorktreeProvenance,
    };

    let workspace = WorkspaceEntry::new("fixture", root.canonicalize()?, None);
    let common = workspace.workspace_anchor.join(".git");
    let path = path.canonicalize()?;
    // These fixtures create one linked checkout with a unique basename.
    let admin = common.join("worktrees").join(
        path.file_name()
            .ok_or_else(|| anyhow::anyhow!("missing fixture checkout name"))?,
    );
    let generation = super::worktree_evidence::capture_generation(&path, &common, &admin)?;
    let detail = serde_json::json!({
        "worktree_path": path,
        "worktree_branch": branch,
        "registration": {"execution_root_id": "fixture-root", "generation_token": generation.token},
    });
    db.workspace_entries().upsert(&workspace)?;
    db.execution_root_entries().upsert(&ExecutionRootEntry {
        execution_root_id: "fixture-root".into(),
        workspace_id: workspace.workspace_id,
        filesystem_path: path,
        root_kind: WorkspaceProjectionKind::GitWorktreeRoot,
        worktree: Some(WorktreeArtifactMetadata {
            provenance: WorktreeProvenance::RuntimeCreated,
            registered_by_agent_id: None,
            registered_by_incarnation: None,
            authorized_agent_ids: Vec::new(),
            branch: Some(branch.into()),
            branch_ref: Some(format!("refs/heads/{branch}")),
            head_commit: None,
            detached: false,
            requested_base_ref: None,
            resolved_base_commit: None,
            git_common_dir: Some(common),
            git_dir: Some(admin),
            generation: Some(generation),
            removal_intent: None,
            last_cleanup: None,
            availability: None,
        }),
        created_at: chrono::Utc::now(),
        removed_at: None,
    })?;
    Ok(detail)
}

pub async fn qualified_event_history_fixture() -> Result<(tempfile::TempDir, RuntimeHost)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    config.default_agent_id = "default".into();
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    let identity = host.ensure_default_agent_identity()?;
    let scope = InputEvidenceScope {
        agent_id: identity.agent_id,
        identity_incarnation: identity.incarnation,
    };
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&AgentState::new(&scope.agent_id))?;
    for index in 0..4 {
        let event = AuditEvent::legacy("qualified-history", serde_json::json!({"index": index}));
        let ledger = input_evidence_budget(&host);
        append_qualified_event_for_fixture(host.runtime_db(), &scope, ledger, &event)?;
    }
    Ok((home, host))
}

pub fn test_host() -> (TempDir, RuntimeHost) {
    test_host_with_provider(Arc::new(StubProvider::new("done")))
}

pub fn test_host_with_provider(
    provider: Arc<dyn crate::provider::AgentProvider>,
) -> (TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(config, provider).unwrap();
    host.ensure_default_agent_identity().unwrap();
    (home, host)
}

/// Provider whose turns block until released, for POST /prompt receipt
/// contract tests (#4988): the durable admission must not wait for the
/// provider.
#[derive(Clone, Default)]
pub struct HeldTurnProvider {
    holding: Arc<std::sync::atomic::AtomicBool>,
    released: Arc<tokio::sync::Notify>,
    requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl HeldTurnProvider {
    /// Hold every subsequent provider turn until [`Self::release_turns`].
    pub fn hold_turns(&self) {
        self.holding
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn release_turns(&self) {
        self.holding
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.released.notify_waiters();
    }

    pub fn request_count(&self) -> usize {
        self.requests.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl crate::provider::AgentProvider for HeldTurnProvider {
    async fn complete_turn(
        &self,
        _request: crate::provider::ProviderTurnRequest,
    ) -> anyhow::Result<crate::provider::ProviderTurnResponse> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.holding.load(std::sync::atomic::Ordering::SeqCst) {
            let notified = self.released.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.holding.load(std::sync::atomic::Ordering::SeqCst) {
                notified.await;
            }
        }
        Ok(crate::provider::ProviderTurnResponse {
            blocks: vec![crate::provider::ModelBlock::Text {
                text: "done".into(),
            }],
            stop_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_usage: None,
            normalized_token_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

pub fn mutation_owner(runtime: &RuntimeHandle) -> &super::mutation_owner::MutationOwner {
    &runtime.inner.mutation_owner
}

pub fn swap_scheduler_audit_frontier(runtime: &RuntimeHandle, value: u64) -> u64 {
    runtime
        .inner
        .scheduler_audit_frontier
        .swap(value, std::sync::atomic::Ordering::AcqRel)
}

pub fn bump_scheduler_audit_frontier(runtime: &RuntimeHandle) -> u64 {
    runtime
        .inner
        .scheduler_audit_frontier
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
}

pub use crate::host::http_fixture::{active_identity, has_no_loaded_agents, input_evidence_budget};

pub use super::state_mutation::work_planning::test_support::publish_unprepared_scheduler_frontier;

pub use crate::runtime_db::temp_fixture::TempRuntimeDb;

pub fn seed_qualified_timers(
    db: &crate::runtime_db::RuntimeDb,
    agent: &AgentState,
    incarnation: u64,
    timers: &[crate::types::TimerRecord],
) -> Result<()> {
    use crate::runtime::resident_scheduling::{SchedulingFamily, SchedulingKey};
    use crate::runtime_db::scheduling_snapshot::{
        prepare_scheduling_write_tx, register_scheduling_writes_tx,
    };
    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: agent.id.clone(),
        identity_incarnation: incarnation,
    };
    let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
        crate::config::StateMemoryLimits::default(),
    )?;
    let scheduling_request = crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
        capture: crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
        byte_limit: 64 * 1024 * 1024,
        record_limit: 65536,
    };
    let keys = timers
        .iter()
        .map(|timer| SchedulingKey::new(SchedulingFamily::Timer, &timer.id))
        .collect();
    db.transaction(|tx| {
        let proof = prepare_scheduling_write_tx(tx, &scope, &keys, &scheduling_request, &ledger)?;
        for timer in timers {
            crate::runtime_db::repositories::upsert_timer_tx(tx, timer)?;
        }
        register_scheduling_writes_tx(tx, &proof, &keys, agent, &scheduling_request).map(|_| ())
    })
}

pub async fn restart_fixture_host(host: RuntimeHost) -> RuntimeHost {
    let config = host.config().as_ref().clone();
    host.shutdown().await.unwrap();
    drop(host);
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap()
}

#[cfg(feature = "http-test-support")]
pub use crate::host::http_fixture::inject_constructor_error;

#[cfg(feature = "http-test-support")]
pub use super::state_mutation::committed_publication::{
    CommittedPublicationDomainTag, PostCommitFaultHooks, PostCommitInjectedDomainFault,
    PostCommitInjectedRebuildFault,
};

#[cfg(feature = "http-test-support")]
pub fn reject_quarantined_constructor(host: &RuntimeHost, agent_id: &str) {
    let incarnation = active_identity(host, agent_id).unwrap().incarnation;
    inject_constructor_error(
        host,
        agent_id,
        super::AgentConstructorQuarantine {
            agent_id: agent_id.to_owned(),
            incarnation,
        }
        .into(),
    );
}

#[cfg(feature = "http-test-support")]
pub fn seed_callback_fixture(
    db: &crate::runtime_db::RuntimeDb,
    mut trigger: crate::types::ExternalTriggerRecord,
) -> Result<String> {
    let token = crate::callbacks::generate_callback_token();
    trigger.token_hash = crate::callbacks::hash_callback_token(&token);
    trigger.token = Some(token.clone());
    db.transaction(|tx| crate::runtime_db::repositories::upsert_external_trigger_tx(tx, &trigger))?;
    Ok(token)
}

pub fn queue_mutation_witness(
    ticket: &str,
    scope: InputEvidenceScope,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<super::mutation_witness::MutationWitness> {
    use crate::runtime_db::input_mutation_receipts::{
        InputMutationFamily, OriginalInputMutationAttempt, PreparedInputMutation,
    };
    super::mutation_witness::MutationWitness::input_mutation(
        ticket.into(),
        OriginalInputMutationAttempt::new(PreparedInputMutation::new(
            InputMutationFamily::Queue,
            ticket.into(),
            vec![scope],
            "a".repeat(64),
            now,
        )?),
    )
}

pub fn identity_incarnation(runtime: &RuntimeHandle) -> u64 {
    runtime.inner.identity_incarnation
}

#[cfg(feature = "http-test-support")]
pub fn observe_known_commit(record: &super::mutation_owner::RecoveryRecord) -> bool {
    record.known.is_some()
}

#[cfg(feature = "http-test-support")]
pub fn reconcile_known_commit(
    reservation: &mut super::mutation_owner::MutationReservation,
    record: super::mutation_owner::RecoveryRecord,
) -> Result<()> {
    super::mutation_owner::MutationReservation::reconcile_all(
        std::slice::from_mut(reservation),
        vec![record.known],
    )?;
    Ok(())
}

#[cfg(feature = "http-test-support")]
pub fn resolve_uncommitted_witness(
    reservations: &mut [super::mutation_owner::MutationReservation],
    key: &super::mutation_owner::RecoveryKey,
    witness: &super::mutation_witness::MutationWitness,
) -> Result<super::mutation_owner::WitnessUnknownResolution> {
    Ok(
        super::mutation_owner::MutationReservation::resolve_input_unknown(
            reservations,
            key,
            witness,
            None,
        )?,
    )
}

#[cfg(feature = "http-test-support")]
pub fn commit_snapshot_for_test(
    reservation: &super::mutation_owner::MutationReservation,
    root: &super::resident_state::AgentSnapshot,
) -> Result<()> {
    reservation.committed_prepared_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.scheduler_observer.clone(),
        root.work.clone(),
        root.tasks.clone(),
        root.scheduling.clone(),
        root.queue_posture,
        root.scheduler_events,
    )?;
    Ok(())
}

#[cfg(feature = "http-test-support")]
pub fn execution_protocol_state(
    db: &crate::runtime_db::RuntimeDb,
    agent_id: &str,
) -> Result<Option<crate::domain::execution_protocol::ExecutionProtocolState>> {
    db.transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
}

#[cfg(feature = "http-test-support")]
pub fn publish_event_fixture(
    storage: &crate::storage::AppStorage,
    effects: &crate::runtime_db::transitions::PostCommitEffects,
) -> usize {
    storage.publish_transition_events(effects).len()
}

#[cfg(feature = "http-test-support")]
pub fn host_mutation_owner(
    host: &RuntimeHost,
    agent_id: &str,
    incarnation: u64,
) -> Result<super::mutation_owner::MutationOwner> {
    host.bridge().mutation_owner_for(agent_id, incarnation)
}

#[cfg(feature = "http-test-support")]
pub async fn reserve_agent_mutations(
    host: &RuntimeHost,
    agent_ids: &[String],
) -> Result<Vec<super::mutation_owner::MutationReservation>> {
    host.reserve_agent_mutations(agent_ids).await
}

#[cfg(feature = "http-test-support")]
pub async fn reserve_mutation_scopes(
    host: &RuntimeHost,
    scopes: &[(String, u64)],
) -> Result<Vec<super::mutation_owner::MutationReservation>> {
    host.reserve_mutation_scopes(scopes).await
}

#[cfg(feature = "http-test-support")]
pub fn seed_supervised_ephemeral_child(
    host: &RuntimeHost,
    parent_id: &str,
    child_id: &str,
) -> Result<crate::types::AgentIdentityRecord> {
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState,
        AgentStatus, AgentVisibility,
    };

    let task_id = format!("task-{child_id}");
    let child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_owned()),
        Some(task_id.clone()),
    );
    let relations = crate::runtime_db::agent_relations::supervised_creation_records(
        &child, parent_id, &task_id, None,
    );
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)?;
    host.cache_agent_identity(&child)?;
    let mut state = AgentState::new(child_id.to_owned());
    state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)?;
    Ok(child)
}

#[cfg(feature = "http-test-support")]
pub async fn execute_delete_agent_tool(
    parent: &RuntimeHandle,
    child_id: &str,
    incarnation: u64,
) -> Result<bool> {
    let outcome = crate::tool::tools::delete_agent::execute(
        parent,
        &serde_json::json!({
            "agent_id": child_id,
            "incarnation": incarnation,
        }),
    )
    .await?;
    Ok(!outcome.is_error())
}

#[cfg(feature = "http-test-support")]
pub async fn execute_deletion_job_for_agent(host: &RuntimeHost, agent_id: &str) -> Result<()> {
    let job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(agent_id)?
        .ok_or_else(|| anyhow::anyhow!("missing deletion job for {agent_id}"))?;
    host.execute_deletion_job(job).await
}

#[cfg(feature = "http-test-support")]
pub fn inject_next_before_cache_update_fault(runtime: &RuntimeHandle) -> Result<()> {
    runtime.inject_next_transition_fault_unchecked(
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate,
    )
}

#[cfg(feature = "http-test-support")]
pub fn inject_next_before_commit_indeterminate_fault(runtime: &RuntimeHandle) -> Result<()> {
    runtime.inject_next_transition_fault_unchecked(
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCommitIndeterminate,
    )
}

#[cfg(feature = "http-test-support")]
pub fn inject_next_before_commit_busy_fault(runtime: &RuntimeHandle) -> Result<()> {
    runtime.inject_next_transition_fault_unchecked(
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCommitBusy,
    )
}

#[cfg(feature = "http-test-support")]
pub fn inject_next_post_commit_projection_fault(
    runtime: &RuntimeHandle,
    fault: super::PostCommitProjectionFault,
) {
    runtime.inject_next_post_commit_projection_fault(fault);
}

#[cfg(feature = "http-test-support")]
pub fn replace_mutation_owner_epoch(
    host: &RuntimeHost,
    agent_id: &str,
    incarnation: u64,
) -> Result<(
    super::mutation_owner::MutationOwner,
    super::mutation_owner::MutationReservation,
)> {
    crate::host::http_fixture::claim_mutation_owner_reserved(host, agent_id, incarnation)
}

#[cfg(feature = "http-test-support")]
pub async fn reconcile_posture_for_test(runtime: &RuntimeHandle) -> Result<()> {
    runtime.reconcile_posture_observation().await
}
