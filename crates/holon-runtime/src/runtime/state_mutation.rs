//! Serialized private candidates and exact post-commit runtime installation.

use super::{
    mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation, PublicationToken},
    *,
};
use crate::runtime_db::{persistence_certainty, PersistenceCertainty};

/// A dropped Work resident is an explicitly unprepared projection, not a
/// business failure. Only this error justifies the bounded re-preparation at
/// settlement read boundaries (#5044); every other error is real.
pub(in crate::runtime) fn work_read_incomplete(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<super::resident_work::WorkReadError>(),
        Some(super::resident_work::WorkReadError::IncompleteLive)
    )
}

#[path = "state_mutation/committed_publication.rs"]
pub(crate) mod committed_publication;

#[path = "state_mutation/prepared_evidence.rs"]
mod prepared_evidence;

#[path = "state_mutation/work_planning.rs"]
pub(crate) mod work_planning;
pub(crate) use work_planning::{
    derive_scheduler_read, ColdSchedulerFacts, PreparedSchedulerRead, SchedulerReadDomains,
};

#[path = "state_mutation/work_preparation.rs"]
mod work_preparation;

#[path = "state_mutation/scheduling_preparation.rs"]
mod scheduling_preparation;
#[path = "state_mutation/task_preparation.rs"]
mod task_preparation;
#[path = "state_mutation/timer_preparation.rs"]
mod timer_preparation;
#[path = "state_mutation/wait_preparation.rs"]
mod wait_preparation;
pub(in crate::runtime) use wait_preparation::WaitSchedulingRead;

#[path = "state_mutation/task_results.rs"]
mod task_results;
#[path = "state_mutation/task_stop_memory.rs"]
mod task_stop_memory;
#[path = "state_mutation/task_stop_readonly.rs"]
mod task_stop_readonly;
#[path = "state_mutation/task_stops.rs"]
mod task_stops;
pub(crate) use task_stop_memory::attach_original_child_memory_to_owner;
pub(crate) use task_stop_memory::attach_original_command_terminal_memory_to_owner;
pub(crate) use task_stop_memory::attach_task_stop_phase_memory_to_original_owner;
#[path = "state_mutation/task_transitions.rs"]
mod task_transitions;
pub(in crate::runtime) use task_stop_readonly::InitialTaskStopReadonlyMember;

#[path = "state_mutation/brief_images.rs"]
mod brief_images;
mod idle_input;
mod input_recovery;
mod live_input;
#[path = "state_mutation/scheduler_audit.rs"]
mod scheduler_audit;
#[path = "state_mutation/turn_barrier.rs"]
mod turn_barrier;
#[path = "state_mutation/turn_inputs.rs"]
mod turn_inputs;
#[path = "state_mutation/work_transitions.rs"]
mod work_transitions;

#[derive(Debug, thiserror::Error)]
#[error("prepared input operation already has its original receipt")]
struct PreparedInputReplay(crate::runtime_db::input_mutation_receipts::InputMutationReceipt);

/// Proven commit certainty of a state-mutation operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateMutationCommitCertainty {
    DefinitelyNotCommitted,
    Committed,
    Unknown,
}

impl StateMutationCommitCertainty {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefinitelyNotCommitted => "definitely_not_committed",
            Self::Committed => "committed",
            Self::Unknown => "unknown",
        }
    }
}

/// Phase in which a state-mutation operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateMutationFailurePhase {
    PreCommit,
    PriorReconciliation,
    SqlCommit,
    DerivedProjection,
    CachePublication,
}

impl StateMutationFailurePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreCommit => "pre_commit",
            Self::PriorReconciliation => "prior_reconciliation",
            Self::SqlCommit => "sql_commit",
            Self::DerivedProjection => "derived_projection",
            Self::CachePublication => "cache_publication",
        }
    }
}

/// Derived runtime domain whose post-commit projection or publication failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DerivedPublicationDomain {
    Current,
    Episodes,
    InputEvidence,
    Work,
    Tasks,
    Scheduling,
    CachePublication,
}

impl DerivedPublicationDomain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Episodes => "episodes",
            Self::InputEvidence => "input_evidence",
            Self::Work => "work",
            Self::Tasks => "tasks",
            Self::Scheduling => "scheduling",
            Self::CachePublication => "cache_publication",
        }
    }
}

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostCommitProjectionFault {
    RecoverableInputEvidence,
    CrossScopeInvariant,
}

/// Typed post-commit failure carrying commit certainty, phase, failed derived
/// domains, scope evidence, recoverability, and the authoritative delivery
/// receipt when this request's SQL commit produced one.
#[derive(Debug)]
pub struct StateMutationPostCommitError {
    pub commit_certainty: StateMutationCommitCertainty,
    pub phase: StateMutationFailurePhase,
    pub scope: super::resident_input_evidence::InputEvidenceScope,
    pub operation_id: String,
    pub failed_domains: Vec<DerivedPublicationDomain>,
    pub recoverable_derived_publication: bool,
    pub invariant_violated: bool,
    pub cross_scope_detected: bool,
    pub delivery_receipt: Option<crate::types::AgentMessageDeliveryReceipt>,
    pub message: String,
    pub source: Option<anyhow::Error>,
}

impl std::fmt::Display for StateMutationPostCommitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for StateMutationPostCommitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|err| err as &(dyn std::error::Error + 'static))
    }
}

/// Typed error when prior reconciliation cannot prove whether an older
/// interrupted operation committed.
#[derive(Debug, thiserror::Error)]
#[error("runtime commit outcome is unknown; no durable receipt proves the original operation {}", key.operation_id)]
pub struct StateMutationReconcileUnknownError {
    pub key: mutation_owner::RecoveryKey,
}

#[derive(Debug, thiserror::Error)]
#[error("agent mutation identity incarnation is no longer current: agent {agent_id}, expected incarnation {expected_incarnation}, actual incarnation {actual_incarnation}, status {status:?}")]
pub struct RuntimeMutationIdentityRetired {
    pub agent_id: String,
    pub expected_incarnation: u64,
    pub actual_incarnation: u64,
    pub status: crate::types::AgentRegistryStatus,
}

enum PrimaryIdentityCheck {
    Durable,
    ContextPublication,
}

#[derive(Default)]
pub(super) struct OwnedMutationTasks {
    closed: bool,
    drain: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    handles: Vec<tokio::task::JoinHandle<()>>,
    resource_refresh: Vec<tokio::task::AbortHandle>,
}

impl OwnedMutationTasks {
    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(super) fn resource_refresh_finished(&self) -> bool {
        self.resource_refresh.iter().all(|task| task.is_finished())
    }

    pub(super) fn all_finished(&self) -> bool {
        self.handles.iter().all(|task| task.is_finished())
            && self
                .drain
                .try_lock()
                .is_ok_and(|tasks| tasks.iter().all(|task| task.is_finished()))
    }
}

#[derive(Debug, Clone)]
struct DeferredRunAbort {
    handle: CurrentRunAbortHandle,
    reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SavedControlCancellation {
    pub(super) key: crate::runtime_db::control_transition::ControlKey,
    pub(super) digest: String,
    pub(super) owner_epoch: u64,
    pub(super) facts: Arc<super::control::PreparedControlCancellation>,
}

#[derive(Debug, Clone)]
pub(crate) struct RuntimeMutationFacts {
    owner_epoch: u64,
    pub(crate) state: Arc<AgentState>,
    episodes: Option<Arc<super::resident_state::ResidentEpisodes>>,
    input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
    work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
    tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
    queue: RuntimeQueue,
    pub(super) queue_posture: Option<crate::queue::QueuePostureFacts>,
    pub(super) scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    pub(crate) current: Option<Arc<crate::runtime_db::current_read_writes::CommittedCurrentWrites>>,
    current_run_abort: Option<CurrentRunAbortHandle>,
    deferred_abort: Option<DeferredRunAbort>,
    control_cancellation: Option<SavedControlCancellation>,
    effects: crate::runtime_db::transitions::PostCommitEffects,
    recovered_install:
        Option<Arc<crate::runtime_db::input_recovery_install::InputRecoveryInstallFacts>>,
    plan_preparation: Option<Arc<super::resource_refresh::WorkPlanPreparation>>,
}

impl RuntimeMutationFacts {
    pub(super) fn finish_plan_preparation(&self) {
        if let Some(preparation) = &self.plan_preparation {
            preparation.source_terminal();
        }
    }

    pub(in crate::runtime) fn for_task_status_metadata_recovery(
        &self,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    ) -> Result<Self> {
        anyhow::ensure!(
            tasks
                .as_ref()
                .is_none_or(|t| t.scope().agent_id == self.state.id),
            "Status recovery Task scope differs"
        );
        let mut facts = self.clone();
        facts.tasks = tasks;
        facts.effects = Default::default();
        facts.deferred_abort = None;
        facts.control_cancellation = None;
        facts.recovered_install = None;
        Ok(facts)
    }
    pub(in crate::runtime) fn task_status_metadata_known(self: &Arc<Self>) -> KnownCommit {
        KnownCommit::State {
            state: self.state.clone(),
            episodes: self.episodes.clone(),
            input_evidence: self.input_evidence.clone(),
            work: self.work.clone(),
            tasks: self.tasks.clone(),
            scheduling: self.scheduling.clone(),
            runtime: Some(self.clone()),
        }
    }

    pub(crate) fn for_cold_external_input(
        owner_epoch: u64,
        state: Arc<AgentState>,
        episodes: Option<Arc<super::resident_state::ResidentEpisodes>>,
        input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
    ) -> Self {
        Self {
            owner_epoch,
            state,
            episodes,
            input_evidence,
            work: None,
            tasks: None,
            scheduling: None,
            current: None,
            queue: RuntimeQueue::default(),
            queue_posture: None,
            scheduler_events: None,
            plan_preparation: None,
            current_run_abort: None,
            deferred_abort: None,
            control_cancellation: None,
            effects: Default::default(),
            recovered_install: None,
        }
    }

    pub(crate) fn with_external_input_commit(
        mut self,
        input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
        work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
        scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
        effects: crate::runtime_db::transitions::PostCommitEffects,
    ) -> Result<Self> {
        if let Some(inputs) = &input_evidence {
            anyhow::ensure!(
                inputs.scope().agent_id == self.state.id,
                "external input commit changed its agent scope"
            );
        }
        anyhow::ensure!(
            work.as_ref()
                .is_none_or(|work| work.scope().agent_id == self.state.id),
            "external Work commit scope differs"
        );
        anyhow::ensure!(
            tasks.as_ref().is_none_or(|tasks| {
                tasks.scope().agent_id == self.state.id
                    && input_evidence
                        .as_ref()
                        .is_none_or(|inputs| inputs.scope() == tasks.scope())
                    && work
                        .as_ref()
                        .is_none_or(|work| work.scope() == tasks.scope())
            }),
            "external Task commit scope differs"
        );
        anyhow::ensure!(
            scheduling
                .as_ref()
                .is_none_or(|domain| domain.scope().agent_id == self.state.id
                    && input_evidence
                        .as_ref()
                        .is_none_or(|inputs| inputs.scope() == domain.scope())
                    && work
                        .as_ref()
                        .is_none_or(|work| work.scope() == domain.scope())
                    && tasks
                        .as_ref()
                        .is_none_or(|tasks| tasks.scope() == domain.scope())),
            "external Scheduling commit scope differs"
        );
        self.scheduling = scheduling;
        self.input_evidence = input_evidence;
        self.work = work;
        self.tasks = tasks;
        // Cold/external installation does not attest the old Current body cut.
        self.current = None;
        if effects.changes_queue() {
            self.queue_posture = effects
                .current_read_writes
                .as_ref()
                .and_then(|writes| writes.queue_posture);
        }
        if !effects.audit_events.is_empty() {
            self.scheduler_events = effects
                .current_read_writes
                .as_ref()
                .and_then(|writes| writes.scheduler_events);
        }
        self.recovered_install = None;
        self.effects = effects;
        strip_input_evidence_payloads(&mut self.effects);
        Ok(self)
    }

    pub(crate) fn external_effects(&self) -> &crate::runtime_db::transitions::PostCommitEffects {
        &self.effects
    }
    pub(super) fn for_input_recovery(
        owner_epoch: u64,
        state: Arc<AgentState>,
        episodes: Arc<super::resident_state::ResidentEpisodes>,
        inputs: Arc<super::resident_input_evidence::ResidentInputEvidence>,
        work: Arc<super::resident_work::ResidentWorkDomain>,
        tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
        scheduling: Arc<super::resident_scheduling::ResidentSchedulingDomain>,
        queue_posture: crate::queue::QueuePostureFacts,
        scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
        messages: Vec<MessageEnvelope>,
        budget: &super::input_evidence_budget::InputEvidenceBudgetLedger,
        original: Option<&Self>,
        outcome: &crate::runtime_db::input_mutation_receipts::InputMutationScopeOutcome,
        applied: bool,
        identity: Option<crate::types::AgentIdentityRecord>,
        cache: crate::runtime_db::input_recovery_install::InputRecoveryInstallFacts,
    ) -> Result<Self> {
        anyhow::ensure!(
            outcome.scope.agent_id == state.id
                && inputs.belongs_to(&outcome.scope)
                && work.scope() == &outcome.scope
                && tasks
                    .as_ref()
                    .is_none_or(|tasks| tasks.scope() == &outcome.scope)
                && scheduling.scope() == &outcome.scope
                && cache.scope == outcome.scope
                && cache.keys == outcome.install_keys,
            "input recovery scope differs"
        );
        let mut queue = RuntimeQueue::default();
        for message in messages {
            anyhow::ensure!(message.agent_id == state.id, "input recovery queue differs");
            queue.push(message);
        }
        let _ = budget;
        let current_run_abort = original
            .filter(|original| original.owner_epoch == owner_epoch)
            .and_then(|original| original.current_run_abort.clone())
            .filter(|handle| state.current_run_id.as_ref() == Some(&handle.run_id));
        let inputs = if inputs.prepared_owner_epoch() == Some(owner_epoch) {
            inputs
        } else {
            Arc::new((*inputs).clone().with_owner_epoch(owner_epoch))
        };
        Ok(Self {
            owner_epoch,
            state,
            episodes: Some(episodes),
            input_evidence: Some(inputs),
            work: Some(work),
            tasks,
            scheduling: Some(scheduling),
            current: None,
            queue,
            queue_posture: Some(queue_posture),
            scheduler_events,
            current_run_abort,
            deferred_abort: applied
                .then(|| original.and_then(|original| original.deferred_abort.clone()))
                .flatten(),
            control_cancellation: original
                .and_then(|original| original.control_cancellation.clone()),
            plan_preparation: original.and_then(|original| original.plan_preparation.clone()),
            recovered_install: Some(Arc::new(cache)),
            effects: crate::runtime_db::transitions::PostCommitEffects {
                audit_events: outcome.audit_events.clone(),
                notify_memory_index: outcome.notify_memory_index,
                notify_scheduler: outcome.notify_scheduler,
                agent_identities: identity.into_iter().collect(),
                ..Default::default()
            },
        })
    }

    pub(in crate::runtime) fn for_unchanged_task_stop_partial(&self) -> Result<Self> {
        anyhow::ensure!(
            self.tasks.is_none(),
            "metadata-only Stop cannot discard a prepared Task domain"
        );
        let mut facts = self.clone();
        facts.effects = Default::default();
        facts.deferred_abort = None;
        facts.control_cancellation = None;
        facts.recovered_install = None;
        Ok(facts)
    }
    pub(in crate::runtime) fn partial_task_stop_known(self: &Arc<Self>) -> KnownCommit {
        KnownCommit::State {
            state: self.state.clone(),
            episodes: self.episodes.clone(),
            input_evidence: self.input_evidence.clone(),
            work: self.work.clone(),
            tasks: None,
            scheduling: self.scheduling.clone(),
            runtime: Some(self.clone()),
        }
    }

    pub(super) fn restore_tool_result_event_reads(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        scope: &super::resident_input_evidence::InputEvidenceScope,
        ledger: &super::input_evidence_budget::InputEvidenceBudgetLedger,
        limits: (usize, usize),
    ) -> Result<()> {
        crate::runtime_db::current_query::restore_tool_result_event_reads_tx(
            tx,
            scope,
            ledger,
            limits,
            &mut self.effects.audit_events,
        )
    }

    pub(super) fn suppress_observed_input_replay_publication(&mut self) {
        // Fresh current installation is still necessary. The new invocation
        // cannot reissue old notifications or signal a newly prepared abort.
        self.effects.audit_events.clear();
        self.effects.notify_memory_index = false;
        self.effects.notify_scheduler = false;
        self.effects.fault = None;
        self.deferred_abort = None;
        self.control_cancellation = None;
    }

    pub(super) fn for_control_recovery(
        owner_epoch: u64,
        state: Arc<AgentState>,
        episodes: Arc<super::resident_state::ResidentEpisodes>,
        domains: crate::runtime_db::control_transition::ControlRecoveryDomains,
        budget: &super::input_evidence_budget::InputEvidenceBudgetLedger,
        facts: crate::runtime_db::control_transition::ControlRecoveryFacts,
        original_run: Option<CurrentRunAbortHandle>,
        cancellation: Option<SavedControlCancellation>,
    ) -> Result<Self> {
        anyhow::ensure!(
            domains.work.scope().agent_id == state.id
                && domains.inputs.belongs_to(domains.work.scope())
                && domains.tasks.scope() == domains.work.scope()
                && domains.scheduling.scope() == domains.work.scope()
                && episodes.belongs_to(&state.id, domains.work.scope().identity_incarnation),
            "Control recovery domains changed namespace"
        );
        tracing::debug!(agent_id = %state.id, waits = facts.waits.len(),
            timer_wakes = facts.timer_wakes.len(),
            "installing coherent Control recovery facts");
        let mut queue = RuntimeQueue::default();
        for message in facts.current_queue_messages {
            anyhow::ensure!(
                message.agent_id == state.id,
                "Control recovery queue scope differs"
            );
            queue.push(message);
        }
        let _ = budget;
        let current_run_abort =
            original_run.filter(|handle| state.current_run_id.as_ref() == Some(&handle.run_id));
        let mut effects = *facts.transition.effects;
        strip_input_evidence_payloads(&mut effects);
        let inputs = if domains.inputs.prepared_owner_epoch() == Some(owner_epoch) {
            domains.inputs
        } else {
            Arc::new((*domains.inputs).clone().with_owner_epoch(owner_epoch))
        };
        Ok(Self {
            owner_epoch,
            state,
            episodes: Some(episodes),
            input_evidence: Some(inputs),
            work: Some(domains.work),
            tasks: Some(domains.tasks),
            scheduling: Some(domains.scheduling),
            current: None,
            queue,
            queue_posture: Some(facts.queue_posture),
            scheduler_events: Some(facts.scheduler_events),
            current_run_abort,
            deferred_abort: None,
            control_cancellation: cancellation,
            effects,
            recovered_install: None,
            plan_preparation: None,
        })
    }
}

pub(super) struct RuntimeMutation {
    runtime: RuntimeHandle,
    reservations: Vec<MutationReservation>,
    // Declaration order emits the wake after the reservation releases.
    _resource_owner_wake: super::resource_refresh::ResourceOwnerWake,
    primary_index: usize,
    metadata: Vec<Option<Arc<IdentityMutationFacts>>>,
    task_stop_readonly: Vec<Arc<InitialTaskStopReadonlyMember>>,
    episodes: Option<Arc<super::resident_state::ResidentEpisodes>>,
    input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
    work: Option<Arc<super::resident_work::ResidentWorkDomain>>,
    tasks: Option<Arc<super::resident_task::ResidentTaskDomain>>,
    scheduling: Option<Arc<super::resident_scheduling::ResidentSchedulingDomain>>,
    candidate: Box<RuntimeAgent>,
    current: Option<Arc<crate::runtime_db::current_read_writes::CommittedCurrentWrites>>,
    queue_posture: Option<crate::queue::QueuePostureFacts>,
    scheduler_events: Option<crate::runtime_db::current_query::SchedulerEventFacts>,
    base: RuntimeMutationBaseline,
    deferred_abort: Option<DeferredRunAbort>,
    control_cancellation: Option<SavedControlCancellation>,
    measurement_started: Option<std::time::Instant>,
    plan_preparation: Option<Arc<super::resource_refresh::WorkPlanPreparation>>,
}

struct RuntimeMutationBaseline {
    state: Arc<AgentState>,
    queue: RuntimeQueue,
    current_run_abort: Option<CurrentRunAbortHandle>,
}

impl RuntimeMutationBaseline {
    fn new(state: Arc<AgentState>, candidate: &RuntimeAgent) -> Self {
        Self {
            state,
            queue: candidate.queue.clone(),
            current_run_abort: candidate.current_run_abort.clone(),
        }
    }

    fn restore(&self, candidate: &mut RuntimeAgent) {
        candidate.state = self.state.as_ref().clone();
        candidate.queue = self.queue.clone();
        candidate.current_run_abort = self.current_run_abort.clone();
    }
}

impl RuntimeMutation {
    pub(super) fn committed_state(&self) -> &AgentState {
        self.base.state.as_ref()
    }

    fn refresh_baseline(&mut self) -> Result<()> {
        let root = self.capture_published_root()?;
        self.base = RuntimeMutationBaseline::new(root.state.clone(), &self.candidate);
        Ok(())
    }

    fn restore_candidate(&mut self) {
        self.base.restore(&mut self.candidate);
    }
}

impl std::ops::Deref for RuntimeMutation {
    type Target = RuntimeAgent;

    fn deref(&self) -> &Self::Target {
        &self.candidate
    }
}

impl std::ops::DerefMut for RuntimeMutation {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.candidate
    }
}

impl RuntimeMutation {
    pub(super) fn attach_plan_preparation(
        &mut self,
        preparation: Arc<super::resource_refresh::WorkPlanPreparation>,
    ) -> Result<()> {
        preparation.validate_scope(&self.input_evidence_scope())?;
        self.plan_preparation = Some(preparation);
        Ok(())
    }

    pub(super) fn input_evidence_scope(
        &self,
    ) -> super::resident_input_evidence::InputEvidenceScope {
        let reservation = &self.reservations[self.primary_index];
        super::resident_input_evidence::InputEvidenceScope {
            agent_id: reservation.agent_id().to_owned(),
            identity_incarnation: reservation.identity_incarnation(),
        }
    }

    pub(in crate::runtime) fn validate_original_command_source_scope(
        &self,
        scope: &super::resident_input_evidence::InputEvidenceScope,
        owner_epoch: u64,
    ) -> Result<()> {
        let reservation = &self.reservations[self.primary_index];
        reservation.validate_owner(
            &self.runtime.inner.mutation_owner,
            "validate_original_command_source_scope",
        )?;
        anyhow::ensure!(
            reservation.agent_id() == scope.agent_id
                && reservation.identity_incarnation() == scope.identity_incarnation
                && reservation.owner_epoch() == owner_epoch,
            "Command registration original scope/owner differs"
        );
        Ok(())
    }

    /// Stage 6 (#6049): Hydrate only the narrow observer/turn-start slice
    /// (`RecentBriefs(SCHEDULER_BRIEF_LIMIT)` + live execution protocol and
    /// active turn roots) without loading historical Transcripts, Turns, Tools,
    /// or Messages onto `AgentSnapshot.input_evidence`. This keeps memory-only
    /// observer projections (`operator_state`, `capture_observer_scheduler_from_root`)
    /// coherent until Stage 7 retires `AgentSnapshot.input_evidence`.
    pub(super) async fn prepare_narrow_observer_inputs(
        &mut self,
        extra_mandatory_roots: std::collections::BTreeSet<
            super::resident_input_evidence::InputEvidenceKey,
        >,
    ) -> Result<()> {
        self.prepare_narrow_observer_inputs_with_interrupted(
            extra_mandatory_roots,
            Default::default(),
        )
        .await
    }

    pub(super) async fn prepare_narrow_observer_inputs_with_interrupted(
        &mut self,
        extra_mandatory_roots: std::collections::BTreeSet<
            super::resident_input_evidence::InputEvidenceKey,
        >,
        interrupted_sources: std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let version = self.runtime.inner.config_snapshot.load_full();
        let config = if version.provider_reconfig.is_some() {
            version.model_catalog.resolved_context_config(
                &version.base_context_config,
                self.candidate.state.model_override.as_ref(),
            )
        } else {
            version.base_context_config.clone()
        };
        let (mut roots, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        roots.extend(extra_mandatory_roots);
        let mut windows = Vec::new();
        super::scheduler::include_scheduler_brief_window(&mut windows);
        let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: None,
            windows,
            mandatory_roots: roots,
            interrupted_sources,
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        self.prepare_owner_input_request(&request, config.recent_episode_candidates)
            .await
    }

    /// Non-context planners derive their default policy once at this explicit
    /// boundary. Loaded context supplies its already frozen request directly.
    pub(super) async fn prepare_owner_inputs(
        &mut self,
        extra_mandatory_roots: std::collections::BTreeSet<
            super::resident_input_evidence::InputEvidenceKey,
        >,
        interrupted_sources: std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let version = self.runtime.inner.config_snapshot.load_full();
        let config = if version.provider_reconfig.is_some() {
            version.model_catalog.resolved_context_config(
                &version.base_context_config,
                self.candidate.state.model_override.as_ref(),
            )
        } else {
            version.base_context_config.clone()
        };
        let model = version
            .model_catalog
            .effective_model(self.candidate.state.model_override.as_ref());
        let history = super::turn::context_history_preparation(&self.candidate.state.id, &model);
        let (mut roots, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        roots.extend(extra_mandatory_roots);
        let mut request = super::context_capture::context_input_evidence_request(
            &self.candidate.state,
            None,
            &config,
            history,
            roots,
            record_limit,
            byte_limit,
        )?;
        request.interrupted_sources = interrupted_sources;
        self.prepare_owner_input_request(&request, config.recent_episode_candidates)
            .await
    }

    /// Same-reservation preparation preserves the caller's policy and the
    /// runtime's fixed scheduler dependency. It never reselects a model.
    #[inline(never)]
    pub(super) fn prepare_owner_input_request<'a>(
        &'a mut self,
        request: &'a crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
        recent_episode_limit: usize,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.prepare_owner_input_request_inner(request, recent_episode_limit, None)
                .await
                .map(|_| ())
        })
    }

    async fn prepare_owner_input_request_inner(
        &mut self,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
        recent_episode_limit: usize,
        scheduling_capture: Option<&super::resident_scheduling::SchedulingCaptureRequest>,
    ) -> Result<()> {
        use super::input_preparation::{
            prepare_reserved_input_domains_with_scheduling, InputPreparation, InputPreparationCause,
        };
        use super::resident_input_evidence::InputEvidenceFamily as Family;
        let root = self
            .runtime
            .inner
            .mutation_owner
            .capture()?
            .context("input preparation requires a published owner root")?;
        anyhow::ensure!(
            root.state.as_ref() == &self.candidate.state,
            "input preparation cannot publish a private candidate"
        );
        let (_, _record_limit, _byte_limit) = self.context_input_evidence_policy()?;

        let input_roles = self.owner_input_query_roles()?;
        if let Some(query) = &request.query {
            anyhow::ensure!(
                query
                    .ledger
                    .same_ledger(&self.runtime.inner.input_evidence_budget),
                "Input query preparation changed owner ledger"
            );
        }
        // Owner expansion is a selector union, not a new owning read. Reuse a
        // request already covering the owner; only actual growth needs a clone.
        let query_covered = request.query.as_ref().map_or_else(
            || {
                input_roles.selection
                    == super::resident_input_evidence::InputQuerySelection::default()
            },
            |query| {
                input_roles
                    .selection
                    .required_keys
                    .is_subset(&query.selection.required_keys)
                    && input_roles.selection.birth_after.is_none_or(|after| {
                        query.selection.birth_after.is_some_and(|old| old <= after)
                    })
            },
        );
        let state = &self.candidate.state;
        let owner_covered =
            query_covered
                && request.windows.iter().any(|window| {
                    window.selector
                        == super::resident_input_evidence::InputWindowSelector::RecentBriefs
                        && window.limit >= super::scheduler::SCHEDULER_BRIEF_LIMIT
                })
                && self.input_evidence.as_ref().is_none_or(|inputs| {
                    inputs.mandatory_roots().is_subset(&request.mandatory_roots)
                })
                && state
                    .current_turn_id
                    .as_ref()
                    .is_none_or(|turn| request.contains_root(Family::Turn, turn))
                && state
                    .current_execution_binding
                    .as_ref()
                    .is_none_or(|binding| {
                        request.contains_root(Family::Message, &binding.source_message_id)
                            && request.contains_root(Family::Turn, &binding.turn_id)
                            && binding.activation_id.as_ref().is_none_or(|attempt| {
                                request.contains_root(Family::Attempt, attempt)
                            })
                            && binding.work_item_id.as_ref().is_none_or(|work| {
                                request.contains_root(Family::WorkExecution, work)
                            })
                    });
        let request = if owner_covered {
            std::borrow::Cow::Borrowed(request)
        } else {
            let mut request = request.clone();
            // Replacing Input must not invalidate the scheduler on this root.
            if !request.windows.iter().any(|window| {
                window.selector == super::resident_input_evidence::InputWindowSelector::RecentBriefs
            }) {
                crate::runtime_db::repositories::reserve_source_vec_slot(&mut request.windows)?;
            }
            super::scheduler::include_scheduler_brief_window(&mut request.windows);
            if request.query.is_some()
                || input_roles.selection
                    != super::resident_input_evidence::InputQuerySelection::default()
            {
                let query = request.query.get_or_insert_with(|| {
                    super::resident_input_evidence::InputQueryRead {
                        selection: Default::default(),
                        ledger: self.runtime.inner.input_evidence_budget.clone(),
                    }
                });
                anyhow::ensure!(
                    query
                        .ledger
                        .same_ledger(&self.runtime.inner.input_evidence_budget),
                    "Input query preparation changed owner ledger"
                );
                for key in &input_roles.selection.required_keys {
                    if !query.selection.required_keys.contains(key) {
                        query.selection.required_keys.insert(key.clone());
                    }
                }
                if let Some(after) = input_roles.selection.birth_after {
                    query.selection.birth_after = Some(
                        query
                            .selection
                            .birth_after
                            .map_or(after, |old| old.min(after)),
                    );
                }
            }
            if let Some(inputs) = &self.input_evidence {
                request.extend_admitted_roots(|| {
                    inputs
                        .mandatory_roots()
                        .iter()
                        .map(|key| (key.family, key.id.as_str()))
                })?;
            }
            if let Some(turn) = &self.candidate.state.current_turn_id {
                request.insert_admitted_root(Family::Turn, turn)?;
            }
            if let Some(binding) = &self.candidate.state.current_execution_binding {
                request.insert_admitted_root(Family::Message, &binding.source_message_id)?;
                request.insert_admitted_root(Family::Turn, &binding.turn_id)?;
                if let Some(attempt) = &binding.activation_id {
                    request.insert_admitted_root(Family::Attempt, attempt)?;
                }
                if let Some(work) = &binding.work_item_id {
                    request.insert_admitted_root(Family::WorkExecution, work)?;
                }
            }
            std::borrow::Cow::Owned(request)
        };
        let scope = self.input_evidence_scope();
        let current_owner_epoch = self.reservations[self.primary_index].owner_epoch();
        let resolve_cause = || {
            let deleting = self
                .runtime
                .inner
                .runtime_db
                .agent_identities()
                .latest_for_mutation(&scope.agent_id)?
                .is_some_and(|identity| {
                    identity.incarnation == scope.identity_incarnation
                        && identity.status == crate::types::AgentRegistryStatus::Deleting
                });
            Ok(if deleting {
                InputPreparationCause::ExistingAdmissionCleanup
            } else {
                match self.input_evidence.as_deref() {
                    None => InputPreparationCause::ValidatedRecovery,
                    Some(inputs) if inputs.prepared_owner_epoch() == Some(current_owner_epoch) => {
                        InputPreparationCause::CoverageMiss
                    }
                    Some(_) => InputPreparationCause::OwnerChange,
                }
            })
        };
        let default_scheduling = super::resident_scheduling::SchedulingCaptureRequest::current();
        // A published query is a cache, not a live consumer. Keep its latest
        // frontier; only registered roles may retain older Events or Queue IDs.
        let current_frontier = self
            .current
            .as_ref()
            .and_then(|writes| writes.query.as_ref())
            .map(|query| crate::runtime_db::current_query::CurrentSelection {
                events_after: Some(query.event_cursor),
                ..Default::default()
            });
        let current_roles = self.runtime.inner.current_queries.snapshot(
            &scope,
            self.reservations[self.primary_index].owner_epoch(),
            current_frontier.as_ref(),
            &self.runtime.inner.input_evidence_budget,
        )?;
        let prepare_current = current_roles.has_live_roles()
            || self
                .current
                .as_ref()
                .is_some_and(|writes| writes.query.is_some());
        let prepared = prepare_reserved_input_domains_with_scheduling(
            &self.runtime.inner.runtime_db,
            &self.reservations[self.primary_index],
            &root,
            resolve_cause,
            &request,
            recent_episode_limit,
            &self.runtime.inner.input_evidence_budget,
            scheduling_capture.unwrap_or(&default_scheduling),
            prepare_current.then_some(&current_roles),
        )?;
        let InputPreparation::Prepared(prepared) = prepared else {
            return Ok(());
        };
        anyhow::ensure!(
            prepared.original_token == root.token
                && prepared.facts.state.as_deref() == Some(prepared.state.as_ref()),
            "prepared input installation changed State"
        );
        self.episodes = Some(prepared.episodes);
        self.input_evidence = Some(prepared.inputs);
        self.current = prepared.current;
        self.queue_posture = Some(prepared.queue_posture);
        self.scheduling = Some(prepared.scheduling);
        let mut queue = prepared.queue;
        queue.retain_resident_envelopes(&self.candidate.queue);
        self.candidate.queue = queue;
        let facts = Arc::new(self.facts(Default::default()));
        let reservation = &mut self.reservations[self.primary_index];
        reservation.begin(crate::ids::audit_event_id())?;
        MutationReservation::committed_all(
            std::slice::from_mut(reservation),
            vec![KnownCommit::State {
                state: facts.state.clone(),
                episodes: facts.episodes.clone(),
                input_evidence: facts.input_evidence.clone(),
                work: facts.work.clone(),
                tasks: facts.tasks.clone(),
                scheduling: facts.scheduling.clone(),
                runtime: Some(facts.clone()),
            }],
        )?;
        // Save exact installation facts synchronously before the first await.
        self.runtime.install_mutation_facts(&facts).await?;
        let observations = MutationReservation::publish_all_known(std::slice::from_mut(
            &mut self.reservations[self.primary_index],
        ))?;
        for observation in observations.into_iter().flatten() {
            trace_publication(observation.token);
        }
        self.runtime.inner.resources.notify();
        self.refresh_baseline()?;
        Ok(())
    }

    pub(super) fn capture_input_evidence(
        &self,
    ) -> Result<super::resident_input_evidence::CapturedInputEvidence> {
        self.input_evidence
            .as_ref()
            .ok_or_else(|| {
                let scope = self.input_evidence_scope();
                self.runtime
                    .inner
                    .runtime_db
                    .unprepared_input_domain_error(&scope, "resident input domain")
            })?
            .capture()
    }

    fn owner_input_query_roles(&self) -> Result<super::input_query_roles::InputQueryRoles> {
        self.runtime.inner.input_queries.snapshot(
            &self.input_evidence_scope(),
            self.reservations[self.primary_index].owner_epoch(),
            &self.runtime.inner.input_evidence_budget,
        )
    }

    fn owner_input_query_source(
        &self,
    ) -> Result<Option<super::resident_input_evidence::OriginalInputQuerySource>> {
        let roles = self.owner_input_query_roles()?;
        if let Some(inputs) = &self.input_evidence {
            if inputs.original_query_source()?.is_some() {
                return inputs.original_query_source_for_roles(roles);
            }
        }
        // Stage 5 (#6049): `TaskBirthSession` / `RunOnceRead` acquires `birth_after`
        // directly from SQLite `BIRTH_ROWS` + `VersionedEvidenceCache` without
        // installing or requiring `ResidentInputEvidence.query`, while key-pinned
        // `required_keys` selectors still require an explicitly prepared source.
        anyhow::ensure!(
            roles.selection.required_keys.is_empty(),
            super::resident_input_evidence::InputQueryError::NeedsPreparation
        );
        Ok(None)
    }

    fn owner_current_query_source(
        &self,
    ) -> Result<Option<Arc<crate::runtime_db::current_query::CurrentQuerySource>>> {
        self.runtime.inner.current_queries.source(
            &self.input_evidence_scope(),
            self.reservations[self.primary_index].owner_epoch(),
            self.current
                .as_ref()
                .and_then(|writes| writes.query.as_ref()),
            &self.runtime.inner.input_evidence_budget,
        )
    }

    pub(super) async fn prepare_current_query(
        &mut self,
        selection: Option<&crate::runtime_db::current_query::CurrentSelection>,
    ) -> Result<()> {
        self.prepare_current_query_in(selection, None, false).await
    }

    async fn prepare_live_current_query_in(&mut self, read_db: Option<&RuntimeDb>) -> Result<()> {
        let needs_preparation = {
            let roles = self.runtime.inner.current_queries.snapshot(
                &self.input_evidence_scope(),
                self.reservations[self.primary_index].owner_epoch(),
                None,
                &self.runtime.inner.input_evidence_budget,
            )?;
            roles.has_live_roles()
                && !self
                    .current
                    .as_ref()
                    .and_then(|writes| writes.query.as_ref())
                    .is_some_and(|query| query.selection.covers(roles.selection()))
        };
        if needs_preparation {
            self.prepare_current_query_in(None, read_db, false).await?;
        }
        Ok(())
    }

    /// Accepted scheduler-facing queries may restore only an already-qualified
    /// Scheduling publication. Pure captures and Current-only reads stay pure.
    pub(in crate::runtime) async fn prepare_current_scheduler_query(
        &mut self,
        read_db: Option<&RuntimeDb>,
    ) -> Result<()> {
        self.prepare_current_query_in(None, read_db, true).await
    }

    async fn prepare_current_query_in(
        &mut self,
        selection: Option<&crate::runtime_db::current_query::CurrentSelection>,
        read_db: Option<&RuntimeDb>,
        restore_scheduling: bool,
    ) -> Result<()> {
        let scope = self.input_evidence_scope();
        let (_, records, bytes) = self.context_input_evidence_policy()?;
        let root = self
            .runtime
            .inner
            .mutation_owner
            .capture()?
            .context("Current preparation root is unpublished")?;
        anyhow::ensure!(
            root.state.as_ref() == &self.candidate.state,
            "Current preparation cannot publish private State"
        );
        let roles = self.runtime.inner.current_queries.snapshot(
            &scope,
            self.reservations[self.primary_index].owner_epoch(),
            selection,
            &self.runtime.inner.input_evidence_budget,
        )?;
        let scheduling_request = (restore_scheduling && self.scheduling.is_none()).then(|| {
            crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                capture: super::resident_scheduling::SchedulingCaptureRequest::current(),
                record_limit: records,
                byte_limit: bytes,
            }
        });
        let prepare = |tx: &rusqlite::Transaction<'_>| {
            let query = crate::runtime_db::current_query::prepare(
                tx,
                &scope,
                Some(roles.selection()),
                &self.runtime.inner.input_evidence_budget,
                (bytes, records),
            )?;
            let scheduling = scheduling_request
                .as_ref()
                .map(|request| {
                    // Metadata invalidates the resident view; it grants no new
                    // qualification. Read the original complete current proof
                    // and reject absent, changed or unqualified canonical rows.
                    let loaded =
                        crate::runtime_db::scheduling_snapshot::load_scheduling_domain_snapshot_tx(
                            tx,
                            &scope,
                            request,
                            &self.runtime.inner.input_evidence_budget,
                        )?
                        .require_current()?;
                    anyhow::ensure!(
                        loaded.facts.state.as_deref() == Some(root.state.as_ref())
                            && loaded.facts.identity.as_ref() == Some(query.identity.as_ref())
                            && loaded.facts.control_revision.is_some(),
                        "Current and Scheduling query observations differ"
                    );
                    Ok::<_, anyhow::Error>(Arc::new(loaded.resident))
                })
                .transpose()?;
            Ok((query, scheduling))
        };
        let (query, scheduling) = match read_db {
            Some(db) => db.with_read(|connection| {
                let tx = connection.transaction()?;
                let query = prepare(&tx)?;
                tx.commit()?;
                Ok(query)
            })?,
            None => self
                .runtime
                .inner
                .runtime_db
                .read_for_preparation(prepare)?,
        };
        if let Some(db) = read_db {
            db.check_read_scope()?;
        }
        if let Some(scheduling) = scheduling {
            self.scheduling = Some(scheduling);
        }
        self.current = Some(Arc::new(
            crate::runtime_db::current_read_writes::CommittedCurrentWrites::prepared_query(query),
        ));
        let mut facts = self.facts(Default::default());
        // Preparing Current does not change the already validated State.
        facts.state = root.state.clone();
        let facts = Arc::new(facts);
        let reservation = &mut self.reservations[self.primary_index];
        reservation.begin(crate::ids::audit_event_id())?;
        MutationReservation::committed_all(
            std::slice::from_mut(reservation),
            vec![KnownCommit::State {
                state: facts.state.clone(),
                episodes: facts.episodes.clone(),
                input_evidence: facts.input_evidence.clone(),
                work: facts.work.clone(),
                tasks: facts.tasks.clone(),
                scheduling: facts.scheduling.clone(),
                runtime: Some(facts.clone()),
            }],
        )?;
        self.runtime.install_mutation_facts(&facts).await?;
        let observations = MutationReservation::publish_all_known(std::slice::from_mut(
            &mut self.reservations[self.primary_index],
        ))?;
        for observation in observations.into_iter().flatten() {
            trace_publication(observation.token);
        }
        self.refresh_baseline()?;
        Ok(())
    }

    pub(super) fn context_input_evidence_policy(
        &self,
    ) -> Result<(
        std::collections::BTreeSet<super::resident_input_evidence::InputEvidenceKey>,
        usize,
        usize,
    )> {
        self.runtime.context_input_evidence_policy()
    }

    #[cfg(test)]
    pub(super) fn capture_context_with_inputs(
        &self,
        episode_limit: usize,
        request: &crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest,
    ) -> Result<super::resident_state::CapturedAgentContext> {
        let root = self.capture_published_root()?;
        let mut captured = root.capture_context(episode_limit)?;
        captured.input_evidence = Some(
            root.input_evidence
                .as_ref()
                .ok_or_else(|| {
                    let scope = self.input_evidence_scope();
                    self.runtime
                        .inner
                        .runtime_db
                        .unprepared_input_domain_error(&scope, "resident input domain")
                })?
                .capture_for_request(request)?,
        );
        Ok(captured)
    }

    pub(super) fn defer_abort_current_run(&mut self, reason: impl Into<String>) {
        self.deferred_abort =
            self.candidate
                .current_run_abort
                .clone()
                .map(|handle| DeferredRunAbort {
                    handle,
                    reason: reason.into(),
                });
    }

    #[inline(never)]
    pub(super) fn persist_state<'a>(
        &'a mut self,
        _storage: &AppStorage,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.persist_state_inner(None, None, None, None, None, false))
    }

    pub(super) async fn persist_state_with_audit(&mut self, audit: AuditEvent) -> Result<()> {
        self.persist_state_inner(None, None, None, None, Some(audit), false)
            .await
    }

    /// Atomically persist an interactive control-plane state mutation and its
    /// audit event in a single high-priority write-queue turn.
    pub(super) async fn persist_control_state_with_audit(
        &mut self,
        audit: AuditEvent,
    ) -> Result<()> {
        self.persist_state_inner(None, None, None, None, Some(audit), true)
            .await
    }

    pub(super) async fn persist_state_with_started_turn(&mut self, turn: TurnRecord) -> Result<()> {
        self.persist_state_inner(Some(turn), None, None, None, None, false)
            .await
    }

    pub(super) async fn persist_started_dispatch(
        &mut self,
        turn: TurnRecord,
        start: crate::runtime_db::dispatch_memory::DispatchMemoryStart,
        original_claim: Option<super::started_dispatch::OriginalDispatchClaim>,
    ) -> Result<()> {
        Box::pin(self.persist_state_inner(
            Some(turn),
            Some(start),
            original_claim,
            None,
            None,
            false,
        ))
        .await
    }

    #[inline(never)]
    pub(super) fn persist_current_run_abort<'a>(
        &'a mut self,
        intent: crate::runtime_db::current_run_abort::CurrentRunAbortIntent,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.persist_state_inner(None, None, None, Some(intent), None, true))
    }

    async fn persist_state_inner(
        &mut self,
        started_turn: Option<TurnRecord>,
        dispatch_start: Option<crate::runtime_db::dispatch_memory::DispatchMemoryStart>,
        original_claim: Option<super::started_dispatch::OriginalDispatchClaim>,
        abort_intent: Option<crate::runtime_db::current_run_abort::CurrentRunAbortIntent>,
        audit: Option<AuditEvent>,
        control_priority: bool,
    ) -> Result<()> {
        self.validate_candidate_identity()?;
        if &self.candidate.state == self.committed_state()
            && started_turn.is_none()
            && abort_intent.is_none()
            && audit.is_none()
        {
            return self.install_transient().await;
        }
        let started = std::time::Instant::now();
        let event = AuditEvent::legacy(
            "agent_state_mutated",
            serde_json::json!({
                "agent_id": self.candidate.state.id,
            }),
        );
        let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
            agent_id: self.candidate.state.id.clone(),
            expected_incarnation: Some(self.runtime.inner.identity_incarnation),
            agent_state: crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(self.committed_state().clone())),
                record: Box::new(self.candidate.state.clone()),
            },
            audit_events: std::iter::once(event.clone()).chain(audit).collect(),
            fault: self.runtime.take_transition_fault(),
        };
        let intended_state = command.agent_state.record.clone();
        let prepared = if let Some(intent) = abort_intent {
            crate::runtime_db::transitions::PreparedInputTransition::current_run_abort(
                self.input_evidence_scope(),
                event.id,
                Utc::now(),
                command,
                intent,
            )?
        } else if started_turn.is_none() && dispatch_start.is_none() && original_claim.is_none() {
            crate::runtime_db::transitions::PreparedInputTransition::plain_posture(
                self.input_evidence_scope(),
                event.id,
                Utc::now(),
                command,
            )?
        } else {
            crate::runtime_db::transitions::PreparedInputTransition::posture(
                self.input_evidence_scope(),
                event.id,
                Utc::now(),
                command,
                started_turn,
            )?
        };
        let prepared = match dispatch_start {
            Some(start) => prepared.with_dispatch_memory(
                crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Started {
                    start: Box::new(start),
                },
            )?,
            None => prepared,
        };
        let prepared = match original_claim {
            Some(claim) => prepared.with_original_dispatch_claim(claim)?,
            None => prepared,
        };
        let prepared = if control_priority {
            prepared.with_control_priority()
        } else {
            prepared
        };
        let result = self.commit_prepared_input_transition(prepared).await;
        crate::diagnostics::record_storage_persist_state(started.elapsed());
        let commit = result?;
        if !commit.applied && intended_state.as_ref() != self.committed_state() {
            return Err(
                crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation(
                    "agent_state",
                    &self.candidate.state.id,
                )
                .into(),
            );
        }
        self.runtime.apply_transition_commit(commit).await;
        Ok(())
    }

    // The closure adapts an existing typed repository command. It cannot
    // observe or mutate the live RuntimeAgent while SQL is in progress.
    #[inline(never)]
    pub(super) fn commit_transition<'a>(
        &'a mut self,
        operation_id: String,
        commit: impl FnOnce(&super::resident_input_evidence::InputEvidenceScope) -> Result<TransitionCommit>
            + Send
            + 'a,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TransitionCommit>> + Send + 'a>>
    {
        // Keep transaction future construction out of nested runtime polls.
        let scope = self.input_evidence_scope();
        Box::pin(self.commit_transition_inner(operation_id, None, move || commit(&scope)))
    }

    #[inline(never)]
    fn commit_transition_with_witness<'a>(
        &'a mut self,
        operation_id: String,
        witness: super::mutation_witness::MutationWitness,
        commit: impl FnOnce() -> Result<TransitionCommit> + Send + 'a,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TransitionCommit>> + Send + 'a>>
    {
        // Keep the transaction future out of the prepared-input retry poll frame.
        Box::pin(self.commit_transition_inner(operation_id, Some(witness), commit))
    }

    // Do not retain the queue commit future inline in the scheduler's poll frame.
    #[inline(never)]
    pub(super) fn commit_prepared_queue(
        &mut self,
        operation_id: String,
        queue: crate::runtime_db::transitions::PreparedQueueTransition,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TransitionCommit>> + Send + '_>>
    {
        Box::pin(self.commit_prepared_queue_inner(operation_id, queue))
    }

    async fn commit_prepared_queue_inner(
        &mut self,
        operation_id: String,
        mut queue: crate::runtime_db::transitions::PreparedQueueTransition,
    ) -> Result<TransitionCommit> {
        use crate::runtime_db::transitions::QueueMutation;
        let entry = match &queue.command.mutation {
            QueueMutation::Consume(entry)
            | QueueMutation::Upsert(entry)
            | QueueMutation::SettleWithProviderRecovery { record: entry, .. }
            | QueueMutation::CompareAndSet { record: entry, .. }
            | QueueMutation::ParkProviderDispatch { record: entry, .. }
            | QueueMutation::ConsumeSettledTaskResultRecovery { record: entry, .. } => entry,
        };
        if matches!(
            entry.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) && !queue
            .command
            .message_evidence
            .iter()
            .any(|message| message.id == entry.message_id)
        {
            let message = if let Some(message) = self
                .candidate
                .queue
                .peek_next_matching(|message| message.id == entry.message_id)
                .or_else(|| {
                    self.base
                        .queue
                        .peek_next_matching(|message| message.id == entry.message_id)
                }) {
                message.clone()
            } else {
                use super::{
                    resident_input_evidence::{
                        InputEvidenceFamily as Family, InputEvidenceKey as Key,
                        PreparedInputEvidence,
                    },
                    versioned_domain::ScopeLiveness,
                };
                use crate::runtime_db::{
                    cached_scoped_evidence_reader::CachedScopedEvidenceReader,
                    context_inputs::ContextDurableRead,
                };
                let key = Key::new(Family::Message, &entry.message_id);
                let resident_message = self
                    .input_evidence
                    .as_ref()
                    .and_then(|inputs| inputs.capture().ok())
                    .and_then(|captured| {
                        captured.lookup(&key).ok().flatten().and_then(|record| {
                            match &record.record {
                                PreparedInputEvidence::Message(message) => Some(message.clone()),
                                _ => None,
                            }
                        })
                    });
                match resident_message {
                    Some(message) => message,
                    None => {
                        let scope = self.input_evidence_scope();
                        let committed_state = self.committed_state();
                        self.runtime
                            .inner
                            .runtime_db
                            .read_for_preparation_labelled("queue.pending_message_body", |tx| {
                                let scope_read =
                                    ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                                anyhow::ensure!(
                                    scope_read.facts().state.as_deref() == Some(committed_state)
                                        && scope_read.facts().control_revision.is_some(),
                                    "pending mutation canonical State changed during Message lookup"
                                );
                                let reader = CachedScopedEvidenceReader::new(
                                    tx,
                                    scope.clone(),
                                    &scope_read,
                                    ScopeLiveness::ActiveOnly,
                                    scope_read.facts().control_revision,
                                )?;
                                reader
                                    .message_by_id(&entry.message_id)?
                                    .context("pending mutation canonical Message was pruned")
                            })?
                    }
                }
            };
            queue.command.message_evidence.push(message);
        }
        let expected_admission = if let Some(admission) = &queue.supervised_invocation {
            let [message] = queue.command.message_evidence.as_slice() else {
                bail!("supervised invocation omitted its original source");
            };
            Some(
                crate::runtime_db::input_mutation_receipts::SupervisedInvocationAdmissionAck {
                    parent_scope: admission.parent_scope.clone(),
                    parent_task_id: admission.parent_task.id.clone(),
                    child_scope: self.input_evidence_scope(),
                    source_message_id: message.id.clone(),
                    source_turn_id: message.turn_id.clone(),
                },
            )
        } else {
            None
        };
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::queue(
            self.input_evidence_scope(),
            operation_id,
            Utc::now(),
            queue,
        )?;
        if let Some(expected) = expected_admission {
            let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
            anyhow::ensure!(
                matches!(
                    result,
                    crate::runtime_db::input_mutation_receipts::InputMutationResult::SupervisedInvocationAdmission { ack }
                        if *ack == expected
                ),
                "supervised invocation receipt differs from its original admission"
            );
            Ok(commit)
        } else {
            self.commit_prepared_input_transition(prepared).await
        }
    }

    pub(super) async fn commit_prepared_terminal(
        &mut self,
        operation_id: String,
        command: crate::runtime_db::transitions::TurnTerminalTransitionCommand,
    ) -> Result<TransitionCommit> {
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::terminal(
            self.input_evidence_scope(),
            operation_id,
            Utc::now(),
            command,
        )?;
        self.commit_prepared_input_transition(prepared).await
    }

    pub(super) async fn append_original_audit_event(&mut self, event: AuditEvent) -> Result<()> {
        self.append_audit_event(event, true).await
    }

    /// Append a pure observation event.
    ///
    /// Observation appends never consume a pending transition-fault fixture.
    /// The fixture targets the next state transition, and an independent Audit
    /// transition cannot honor every armed fault point, so consuming the fault
    /// here would silently drop a point that belongs to a later transition.
    pub(super) async fn append_observation_audit_event(&mut self, event: AuditEvent) -> Result<()> {
        self.append_audit_event(event, false).await
    }

    async fn append_audit_event(
        &mut self,
        event: AuditEvent,
        consumes_transition_fault: bool,
    ) -> Result<()> {
        self.runtime.inner.storage.event_log().ensure_writable()?;
        anyhow::ensure!(
            &self.state == self.committed_state(),
            "independent Audit requires the original acknowledged State"
        );
        let scope = self.input_evidence_scope();
        if let Some(event) = self
            .runtime
            .inner
            .runtime_db
            .audit_events()
            .append_retiring_observation(&scope, &event)?
        {
            // Existing cleanup may observe retirement, never admit a new body.
            if let Err(error) = self
                .runtime
                .inner
                .storage
                .event_log()
                .publish_committed_event(Some(scope.agent_id), &event)
            {
                tracing::warn!(error = %error, event_id = %event.id, "failed to publish retiring Audit observation");
            }
            return Ok(());
        }
        let fault = if consumes_transition_fault {
            self.runtime.take_transition_fault()
        } else {
            None
        };
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::audit(
            scope,
            event.id.clone(),
            Utc::now(),
            event,
            fault,
        )?;
        let commit = self.commit_prepared_input_transition(prepared).await?;
        self.runtime.apply_transition_commit(commit).await;
        Ok(())
    }

    pub(super) async fn append_original_audit_events(
        &mut self,
        events: Vec<AuditEvent>,
    ) -> Result<()> {
        self.runtime.inner.storage.event_log().ensure_writable()?;
        anyhow::ensure!(
            &self.state == self.committed_state(),
            "independent Audit requires the original acknowledged State"
        );
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::audit_many(
            self.input_evidence_scope(),
            crate::ids::audit_event_id(),
            Utc::now(),
            events,
            self.runtime.take_transition_fault(),
        )?;
        let commit = self.commit_prepared_input_transition(prepared).await?;
        self.runtime.apply_transition_commit(commit).await;
        Ok(())
    }

    /// Freeze original command/targets before SQL. A receipt replay supplies no
    /// historical installation candidate and is resolved from a fresh read view.
    #[inline(never)]
    pub(super) fn commit_prepared_input_transition<'a>(
        &'a mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TransitionCommit>> + Send + 'a>>
    {
        Box::pin(async move {
            anyhow::ensure!(
                prepared.descriptor().family()
                    != crate::runtime_db::input_mutation_receipts::InputMutationFamily::Task,
                "Task receipt requires its typed runtime adapter"
            );
            anyhow::ensure!(
                prepared.descriptor().family()
                    != crate::runtime_db::input_mutation_receipts::InputMutationFamily::ExternalTrigger,
                "Trigger receipt requires its typed runtime adapter"
            );
            let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
            anyhow::ensure!(
                matches!(
                    result,
                    crate::runtime_db::input_mutation_receipts::InputMutationResult::Transition
                ),
                "transition receipt has another result family"
            );
            Ok(commit)
        })
    }

    pub(in crate::runtime) fn scheduling_writer_request(
        &self,
    ) -> Result<crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest> {
        let work = self.owner_work_load_request()?;
        Ok(
            crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                capture: super::resident_scheduling::SchedulingCaptureRequest::current(),
                record_limit: work.record_limit,
                byte_limit: work.byte_limit,
            },
        )
    }
    pub(super) fn commit_prepared_external_trigger_transition<'a>(
        &'a mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        TransitionCommit,
                        crate::runtime_db::transitions::ExternalTriggerMutationOutcome,
                    )>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            anyhow::ensure!(prepared.descriptor().family()==
                crate::runtime_db::input_mutation_receipts::InputMutationFamily::ExternalTrigger,
                "Trigger receipt requires its typed runtime adapter");
            let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
            let crate::runtime_db::input_mutation_receipts::InputMutationResult::ExternalTrigger {
                outcome,
            } = result
            else {
                anyhow::bail!("Trigger receipt has another result family");
            };
            Ok((commit, *outcome))
        })
    }

    pub(super) async fn commit_context_budget_stop_recovery(
        &mut self,
        command: crate::domain::execution_protocol::RecheckContextBudgetStop,
        audit_events: Vec<AuditEvent>,
    ) -> Result<
        crate::runtime_db::transitions::execution_protocol_repository::ExecutionProtocolRecoveryCommitOutcome,
    >{
        let prepared =
            crate::runtime_db::transitions::PreparedInputTransition::context_budget_stop_recovery(
                self.input_evidence_scope(),
                crate::ids::audit_event_id(),
                Utc::now(),
                command,
                audit_events,
            )?;
        let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
        let crate::runtime_db::input_mutation_receipts::InputMutationResult::ContextBudgetStopRecovery {
            outcome,
        } = result
        else {
            anyhow::bail!("context budget recovery receipt has another result family");
        };
        self.runtime.apply_transition_commit(commit).await;
        Ok(outcome)
    }

    pub(super) fn commit_prepared_timer_transition<'a>(
        &'a mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        TransitionCommit,
                        crate::runtime_db::transitions::TimerMutationOutcome,
                    )>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            anyhow::ensure!(
                prepared.descriptor().family()
                    == crate::runtime_db::input_mutation_receipts::InputMutationFamily::Timer,
                "Timer receipt requires its typed runtime adapter"
            );
            let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
            let crate::runtime_db::input_mutation_receipts::InputMutationResult::Timer { outcome } =
                result
            else {
                anyhow::bail!("Timer receipt has another result family");
            };
            Ok((commit, *outcome))
        })
    }

    pub(super) fn commit_prepared_queue_progress<'a>(
        &'a mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        TransitionCommit,
                        Option<crate::runtime_db::transitions::QueueHeadNoProgressOutcome>,
                    )>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
            let crate::runtime_db::input_mutation_receipts::InputMutationResult::QueueHeadNoProgress { outcome } = result else {
                bail!("queue progress receipt has another result family");
            };
            Ok((commit, outcome))
        })
    }

    #[inline(never)]
    fn commit_prepared_input_with_result<'a>(
        &'a mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        TransitionCommit,
                        crate::runtime_db::input_mutation_receipts::InputMutationResult,
                    )>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(self.commit_prepared_input_transition_inner(prepared))
    }

    fn attach_actual_dispatch_memory(
        &self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> Result<crate::runtime_db::transitions::PreparedInputTransition> {
        use crate::runtime_db::dispatch_memory::{
            load_dispatch_memory_binding_by_turn_tx, load_dispatch_memory_binding_tx,
        };
        let scope = self.input_evidence_scope();
        if let Some(ack) = prepared.stopped_provider_pause_ack() {
            let memory = self.runtime.inner.runtime_db.transaction(|tx| {
                crate::runtime_db::provider_admission::load_stopped_provider_pause_memory_tx(
                    tx,
                    &ack,
                    &scope,
                    &self.runtime.inner.input_evidence_budget,
                )
            })?;
            return prepared.with_stopped_provider_pause_memory(memory);
        }
        let mut expected_inactive_binding = None;
        let prepared = self.runtime.attach_dispatch_memory_with_binding(prepared, |tx, prepared| {
            if let Some(turn_id) = prepared.actual_memory_terminal_turn_id() {
                if let Some(source) = prepared
                    .claim_only_queue_terminal_source(self.committed_state())
                {
                    let state = self.committed_state();
                    let run_id = state.current_run_id.as_deref().context("claim run missing")?;
                    let lease = self.runtime.inner.control_cancellations.run_for(run_id)
                        .context("claim-only terminal has no original processing lease")?;
                    anyhow::ensure!(lease.source_message_id() == source,
                        "claim-only terminal differs from its original source");
                    let actual: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM queue_entries q JOIN messages m ON m.message_id=q.message_id AND m.agent_id=q.agent_id JOIN agent_states s ON s.agent_id=q.agent_id WHERE q.agent_id=?1 AND q.message_id=?2 AND q.status='dequeued' AND json_extract(q.payload_json,'$.status')='dequeued' AND s.current_run_id=?3 AND json_extract(s.payload_json,'$.current_run_id')=?3 AND json_extract(s.payload_json,'$.current_turn_id') IS NULL AND json_extract(s.payload_json,'$.current_execution_binding') IS NULL AND s.turn_index=?4) AND NOT EXISTS (SELECT 1 FROM turn_records WHERE turn_id=?5) AND NOT EXISTS (SELECT 1 FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND identity_incarnation=?6 AND state!='done')",
                        rusqlite::params![scope.agent_id, source, run_id, state.turn_index, turn_id, scope.identity_incarnation],
                        |row| row.get(0),
                    )?;
                    anyhow::ensure!(actual,"claim-only terminal has an actual Turn or changed canonical claim");
                    return Ok(None);
                }
                load_dispatch_memory_binding_by_turn_tx(tx, &scope, turn_id)
            } else if let Some(expected) = prepared
                .inactive_queue_memory_binding(self.committed_state())
                .filter(|_| self.current_run_abort.is_none())
            {
                // Bootstrap has no physical producer. Ordinary business
                // commands still require their exact live run below.
                // Capture the expected execution binding from the interrupted
                // state here and validate it inside the commit transaction
                // before any queue or memory write.
                let binding =
                    load_dispatch_memory_binding_by_turn_tx(tx, &scope, &expected.turn_id)?;
                expected_inactive_binding = Some(expected);
                Ok(binding)
            } else {
                // Work and Focus candidates may already change fields. The
                // original published State, never that candidate, locates the seed.
                load_dispatch_memory_binding_tx(tx, &scope, self.committed_state())
            }
        })?;
        Ok(match expected_inactive_binding {
            Some(expected) => prepared.with_inactive_queue_execution_binding(expected),
            None => prepared,
        })
    }

    async fn commit_prepared_input_transition_inner(
        &mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> Result<(
        TransitionCommit,
        crate::runtime_db::input_mutation_receipts::InputMutationResult,
    )> {
        use crate::runtime_db::input_mutation_receipts::OriginalInputMutationAttempt;
        use crate::runtime_db::transitions::InputMutationExecution;
        self.validate_candidate_identity()?;
        let scopes = self
            .reservations
            .iter()
            .map(
                |reservation| super::resident_input_evidence::InputEvidenceScope {
                    agent_id: reservation.agent_id().to_owned(),
                    identity_incarnation: reservation.identity_incarnation(),
                },
            )
            .collect::<Vec<_>>();
        let prepared = prepared.with_scope_group(scopes)?;
        self.validate_initial_readonly_stop(&prepared)?;
        let prepared = self.attach_actual_dispatch_memory(prepared)?;
        #[cfg(test)]
        if prepared.has_inactive_queue_execution_binding() {
            self.runtime
                .run_bootstrap_inactive_queue_before_commit_hook_for_test(
                    &self.input_evidence_scope(),
                )?;
        }
        let mut supplemental_task_bases =
            crate::runtime_db::transitions::PreparedTaskBaselines::default();
        let retry_candidate =
            RuntimeMutationBaseline::new(Arc::new(self.state.clone()), &self.candidate);
        let retry_deferred_abort = self.deferred_abort.clone();
        let retry_control_cancellation = self.control_cancellation.clone();
        let mut task_preparation_attempts = 0;
        loop {
            task_preparation_attempts += 1;
            let mut saved_runtime = vec![Arc::new(self.facts(Default::default()))];
            for (index, reservation) in self.reservations.iter().enumerate() {
                if index == self.primary_index {
                    continue;
                }
                if let Some(member) = self
                    .task_stop_readonly
                    .iter()
                    .find(|member| member.target().scope.agent_id == reservation.agent_id())
                {
                    if let Some(facts) = member.runtime() {
                        saved_runtime.push(facts.clone());
                    }
                    continue;
                }
                if let Some(bridge) = &self.runtime.inner.host_bridge {
                    if let Some(runtime) = bridge.runtime_for_mutation(reservation).await? {
                        let state = self.metadata[index]
                            .as_ref()
                            .and_then(|facts| facts.state.clone())
                            .context("related loaded runtime has no State")?;
                        saved_runtime.push(Arc::new(
                            runtime
                                .prepare_external_input_facts(
                                    reservation,
                                    state,
                                    reservation.prepared_episodes_for_state_only_commit()?,
                                    reservation.prepared_inputs_for_state_only_commit()?,
                                )
                                .await?,
                        ));
                    }
                }
            }
            let mut task_bases = saved_runtime
                .iter()
                .filter_map(|facts| facts.tasks.clone())
                .collect::<Vec<_>>();
            for reservation in &self.reservations {
                if self
                    .task_stop_readonly
                    .iter()
                    .any(|member| member.target().scope.agent_id == reservation.agent_id())
                {
                    continue;
                }
                if let Some(tasks) = reservation.prepared_tasks_for_state_only_commit()? {
                    if !task_bases.iter().any(|base| base.scope() == tasks.scope()) {
                        task_bases.push(tasks);
                    }
                }
            }
            if task_preparation_attempts == 1 {
                supplemental_task_bases.defer_roots(task_bases);
            }
            let work_request = self.owner_work_load_request()?;
            let (task_request, _task_request_material) = self.owner_task_load_request()?;
            let ledger = self.runtime.inner.input_evidence_budget.clone();
            let input_query_source = self.owner_input_query_source()?;
            let current_query_source = self.owner_current_query_source()?;
            let operation_id = prepared.descriptor().command_nonce().to_owned();
            let witness = super::mutation_witness::MutationWitness::input_mutation(
                operation_id.clone(),
                prepared.recovery_attempt(),
            )
            .and_then(|witness| witness.with_input_runtime(saved_runtime))
            .and_then(|witness| {
                witness.with_initial_task_stop_readonly(self.task_stop_readonly.clone())
            })?;
            let db = self.runtime.inner.runtime_db.clone();
            let scope = self.input_evidence_scope();
            let replay_observation = witness.clone();
            let mut original_result = None;
            let measure_defer = prepared.is_task_result_defer();
            let mut defer_publication = None;
            let result = self
                .commit_transition_inner(operation_id, Some(witness), || {
                    match db
                        .transitions_in_scope(&scope)
                        .commit_prepared_transition_with_input_query_and_task_bases(
                            &prepared,
                            &work_request,
                            &ledger,
                            &task_request,
                            input_query_source.as_ref(),
                            current_query_source.as_ref(),
                            &supplemental_task_bases,
                        )? {
                        InputMutationExecution::Committed { value, receipt } => {
                            defer_publication = measure_defer.then(|| {
                                crate::diagnostics::attribution::TASK_RESULT_DEFER_PUBLICATION
                                    .start()
                            });
                            replay_observation
                                .mark_original_input_receipt_pending(&receipt, false)?;
                            original_result = Some(receipt.outcome.result);
                            Ok(value)
                        }
                        InputMutationExecution::Replayed { receipt } => {
                            replay_observation.mark_input_storage_replayed()?;
                            Err(PreparedInputReplay(receipt).into())
                        }
                    }
                })
                .await;
            drop(defer_publication);
            if let Err(error) = &result {
                if let Some(stale) =
                    error.downcast_ref::<crate::runtime_db::task_snapshot::TaskWriteBaselineStale>()
                {
                    if task_preparation_attempts < 3
                        && persistence_certainty(error)
                            == Some(PersistenceCertainty::DefinitelyNotCommitted)
                    {
                        // The preflight aborted before business SQL and released
                        // its witness. The command, timestamp and nonce stay frozen.
                        let primary_writer = stale.scope == self.input_evidence_scope();
                        let related_writer = self.reservations.iter().any(|reservation| {
                            reservation.agent_id() == stale.scope.agent_id
                                && reservation.identity_incarnation()
                                    == stale.scope.identity_incarnation
                        }) && !self
                            .task_stop_readonly
                            .iter()
                            .any(|member| member.target().scope == stale.scope);
                        if primary_writer || related_writer {
                            if primary_writer
                                && supplemental_task_bases.has_prepared_scope(&stale.scope)
                            {
                                self.reload_owner_task_domain_request(&stale.request)
                                    .await?;
                                supplemental_task_bases
                                    .defer_roots(self.tasks.iter().cloned().collect());
                            }
                            if let Err(preparation) = supplemental_task_bases.reprepare(
                                &self.runtime.inner.runtime_db,
                                stale,
                                &self.runtime.inner.input_evidence_budget,
                            ) {
                                tracing::warn!(
                                    reader_reprepare_failed = true,
                                    attempts = task_preparation_attempts,
                                    agent_id = %stale.scope.agent_id,
                                    error = %preparation,
                                    "Task write baseline reprepare failed"
                                );
                                return Err(preparation);
                            }
                            // Qualification publishes only committed facts. Restore
                            // the frozen business intent after that publication.
                            retry_candidate.restore(&mut self.candidate);
                            self.deferred_abort = retry_deferred_abort.clone();
                            self.control_cancellation = retry_control_cancellation.clone();
                            continue;
                        }
                    } else if task_preparation_attempts >= 3
                        && persistence_certainty(error)
                            == Some(PersistenceCertainty::DefinitelyNotCommitted)
                    {
                        tracing::warn!(
                            reader_reprepare_exhausted = true,
                            attempts = task_preparation_attempts,
                            agent_id = %stale.scope.agent_id,
                            "Task write baseline reprepare attempts exhausted"
                        );
                    }
                } else if task_preparation_attempts
                    < super::versioned_domain::DOMAIN_CONFLICT_RETRY_ATTEMPTS
                    && persistence_certainty(error)
                        == Some(PersistenceCertainty::DefinitelyNotCommitted)
                {
                    let drift = super::versioned_domain::DomainDrift::from_error(error);
                    if drift.any() {
                        tracing::info!(
                            attempts = task_preparation_attempts,
                            agent_id = %scope.agent_id,
                            task_drift = drift.task,
                            work_drift = drift.work,
                            scheduling_drift = drift.scheduling,
                            "reloading stale resident domain from canonical SQLite before retry"
                        );
                        if drift.task {
                            self.reload_owner_task_domain_request(&task_request).await?;
                            supplemental_task_bases
                                .defer_roots(self.tasks.iter().cloned().collect());
                        }
                        if drift.work {
                            self.reload_owner_work_request(&work_request.capture)
                                .await?;
                        }
                        if drift.scheduling {
                            self.reload_owner_scheduling_request(
                                &super::resident_scheduling::SchedulingCaptureRequest::current(),
                            )
                            .await?;
                        }
                        retry_candidate.restore(&mut self.candidate);
                        self.deferred_abort = retry_deferred_abort.clone();
                        self.control_cancellation = retry_control_cancellation.clone();
                        continue;
                    }
                }
            }
            return match result {
                Err(error) if error.downcast_ref::<PreparedInputReplay>().is_some() => {
                    let replay = error
                        .downcast::<PreparedInputReplay>()
                        .expect("checked replay");
                    let PreparedInputReplay(receipt) = replay;
                    self.runtime
                        .reconcile_reserved_mutations(&mut self.reservations)
                        .await?;
                    self.candidate = Box::new(self.runtime.inner.agent.lock().await.clone());
                    self.refresh_baseline()?;
                    let root = self.runtime.inner.mutation_owner.capture()?;
                    self.episodes = root.as_ref().and_then(|root| root.episodes.clone());
                    self.input_evidence =
                        root.as_ref().and_then(|root| root.input_evidence.clone());
                    self.work = root.as_ref().and_then(|root| root.work.clone());
                    self.scheduling = root.as_ref().and_then(|root| root.scheduling.clone());
                    self.queue_posture = root.as_ref().and_then(|root| root.queue_posture);
                    self.scheduler_events = root.as_ref().and_then(|root| root.scheduler_events);
                    self.tasks = root.and_then(|root| root.tasks.clone());
                    self.deferred_abort = None;
                    Ok((
                        TransitionCommit {
                            applied: receipt.outcome.applied,
                            delivery_receipt: receipt.outcome.delivery_receipt,
                            ..Default::default()
                        },
                        receipt.outcome.result,
                    ))
                }
                result => result.and_then(|commit| {
                    Ok((
                        commit,
                        original_result.context("input transaction omitted its original result")?,
                    ))
                }),
            };
        }
    }

    pub(super) async fn commit_input_evidence<T: Send>(
        &mut self,
        operation_id: String,
        commit: impl FnOnce(
                &super::resident_input_evidence::InputEvidenceScope,
            )
                -> Result<crate::runtime_db::input_evidence_writes::InputEvidenceCommit<T>>
            + Send,
    ) -> Result<T> {
        let mut record = None;
        let committed = self
            .commit_transition(operation_id, |scope| {
                let acknowledged = commit(scope)?;
                record = Some(acknowledged.record);
                Ok(TransitionCommit {
                    applied: true,
                    effects: Box::new(crate::runtime_db::transitions::PostCommitEffects {
                        current_read_writes: acknowledged.current_read_writes,
                        agent_state: acknowledged.agent_state,
                        input_evidence_delta: acknowledged.input_delta,
                        work_delta: acknowledged.work_delta,
                        work_delta_requires_prepared_domain: true,
                        task_delta: acknowledged.task_delta,
                        task_delta_requires_prepared_domain: true,
                        notify_memory_index: true,
                        notify_scheduler: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                })
            })
            .await?;
        self.runtime.apply_transition_commit(committed).await;
        record.context("input evidence commit omitted its acknowledged result")
    }

    async fn commit_transition_inner(
        &mut self,
        operation_id: String,
        witness: Option<super::mutation_witness::MutationWitness>,
        commit: impl FnOnce() -> Result<TransitionCommit>,
    ) -> Result<TransitionCommit> {
        self.validate_candidate_identity()?;
        let prior_publications = self
            .reservations
            .iter()
            .map(MutationReservation::capture_ready_snapshot)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let input_witness = witness.as_ref().filter(|witness| {
            witness.kind() == super::mutation_witness::MutationWitnessKind::InputMutation
        });
        let keys_result = match witness.as_ref() {
            Some(witness) => MutationReservation::begin_all_with_witness(
                &mut self.reservations,
                operation_id,
                witness.clone(),
            ),
            None => MutationReservation::begin_all(&mut self.reservations, operation_id),
        };
        let keys = match keys_result {
            Ok(keys) => keys,
            Err(error) => {
                if let Some(witness) = input_witness {
                    witness.release_pending_not_committed(false)?;
                }
                return Err(error.into());
            }
        };
        let result = commit();
        // The synchronous attempt has ended even when its COMMIT ACK is lost.
        // Persist this fact before any async installation or caller cancellation.
        if let Some(witness) = &witness {
            witness.finish_original_attempt();
        }
        let mut committed = match result {
            Ok(committed) => committed,
            Err(error) => {
                if persistence_certainty(&error)
                    == Some(PersistenceCertainty::DefinitelyNotCommitted)
                {
                    if let Some(witness) = input_witness {
                        witness.release_pending_not_committed(false)?;
                    }
                    MutationReservation::definitely_not_committed_all(&mut self.reservations)?;
                    self.restore_candidate();
                    self.deferred_abort = None;
                    self.control_cancellation = None;
                }
                return Err(error);
            }
        };
        if let Some(witness) = input_witness {
            witness.mark_pending_result(committed.applied, false)?;
        }
        if !committed.applied && input_witness.is_none() {
            MutationReservation::definitely_not_committed_all(&mut self.reservations)?;
            self.restore_candidate();
            self.deferred_abort = None;
            self.control_cancellation = None;
            return Ok(committed);
        }
        if !committed.applied {
            self.restore_candidate();
            self.deferred_abort = None;
            self.control_cancellation = None;
        }
        let mut projection_error = None;
        let mut failed_domains: Vec<DerivedPublicationDomain> = Vec::new();
        let mut invariant_violated = false;
        let mut cross_scope_detected = false;
        let primary_scope = self.input_evidence_scope();
        let primary_operation_id = keys[self.primary_index].operation_id.clone();
        let mut domain_failures: Vec<committed_publication::CommittedDomainFailure> = Vec::new();
        #[allow(unused_mut)]
        let mut commit_certainty =
            committed_publication::CommittedPublicationCertainty::ConfirmedCommitted;
        let mut acknowledged_queue = None;
        let changes_queue = committed.effects.changes_queue();
        let changes_events = !committed.effects.audit_events.is_empty();
        let has_current_effects = changes_queue || changes_events;
        let acknowledged_events = committed
            .effects
            .scheduler_events
            .as_ref()
            .and_then(|events| {
                if events.scope == primary_scope {
                    Some(events.facts)
                } else {
                    let safety = committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                    );
                    domain_failures.push(committed_publication::CommittedDomainFailure {
                        domain: committed_publication::CommittedPublicationDomain::SchedulerEvents,
                        safety,
                        reason_code: committed_publication::classify_domain_reason_code(
                            committed_publication::CommittedPublicationDomain::SchedulerEvents,
                            safety,
                            None,
                        ),
                    });
                    cross_scope_detected = true;
                    invariant_violated = true;
                    failed_domains.push(DerivedPublicationDomain::Current);
                    projection_error =
                        Some(anyhow::anyhow!("Event ACK belongs to another State scope"));
                    None
                }
            });
        if changes_queue {
            self.queue_posture = None;
        }
        if changes_events {
            self.scheduler_events = acknowledged_events;
        }
        if let Some(mut current) = committed.effects.current_read_writes.take() {
            let foreign_scope = current.has_foreign_scope(&primary_scope);
            let mut binding_failed = false;
            let mut notification_failed = false;
            let install: Result<()> = (|| {
                if let Err(error) = current
                    .validate_binding(&primary_scope, &self.runtime.inner.input_evidence_budget)
                {
                    binding_failed = true;
                    return Err(error);
                }
                // Qualify committed audit notifications BEFORE the stale-baseline
                // check so any rebuildable baseline mismatch still preserves
                // original `CommittedEventRead` qualification for live streams.
                for event in &mut committed.effects.audit_events {
                    if let Err(error) = current.qualify_notification(event) {
                        notification_failed = true;
                        return Err(error);
                    }
                    // A `Deleting` scope records `CurrentAddressFact::Unprepared`
                    // without birthing new live Current addresses; only a
                    // `Qualified` address missing its record violates integrity.
                    if current.has_qualified_event_address(&event.id)
                        && event.current_record().is_none()
                    {
                        notification_failed = true;
                        anyhow::bail!(
                            "Current tracked audit event failed to qualify for live publication"
                        );
                    }
                }
                if let Some(publication) = &current.query_publication {
                    anyhow::ensure!(
                        self.current
                            .as_ref()
                            .and_then(|prior| prior.query.as_ref())
                            .is_some_and(|prior| Arc::ptr_eq(prior, &publication.baseline)),
                        "Current publication belongs to another baseline"
                    );
                }
                Ok(())
            })();
            if let Err(error) = install {
                // SQL is acknowledged. Fence this projection, then save Known
                // responsibility with all other authoritative commit effects.
                self.current = None;
                let safety = if foreign_scope {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                    )
                } else if binding_failed {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                    )
                } else if notification_failed {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity,
                    )
                } else if let Some(reason) =
                    committed_publication::classify_error_unsafe_reason(&error)
                {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                } else {
                    committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                };
                if foreign_scope {
                    cross_scope_detected = true;
                }
                if matches!(
                    safety,
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                ) {
                    invariant_violated = true;
                }
                domain_failures.push(committed_publication::CommittedDomainFailure {
                    domain: committed_publication::CommittedPublicationDomain::CurrentReadWrites,
                    safety,
                    reason_code: committed_publication::classify_domain_reason_code(
                        committed_publication::CommittedPublicationDomain::CurrentReadWrites,
                        safety,
                        Some(&error),
                    ),
                });
                failed_domains.push(DerivedPublicationDomain::Current);
                projection_error.get_or_insert(error);
            } else {
                if let Some(queue_posture) = current.queue_posture {
                    self.queue_posture = Some(queue_posture);
                    acknowledged_queue = Some(queue_posture);
                }
                if let Some(scheduler_events) = current.scheduler_events {
                    self.scheduler_events = Some(scheduler_events);
                }
                // The baseline is an installation fence, not historical retention.
                current.query_publication = None;
                if !current.is_empty() || current.query.is_some() {
                    // Move admitted maps; missing addresses remain unprepared.
                    self.current = Some(Arc::new(current));
                } else if has_current_effects {
                    self.current = None;
                }
            }
        } else if has_current_effects {
            self.current = None;
        }
        if let Some(mutation) = committed.effects.agent_state.as_ref() {
            if mutation.record.id != self.candidate.state.id {
                return Err(anyhow::Error::new(StateMutationPostCommitError {
                    commit_certainty: StateMutationCommitCertainty::Committed,
                    phase: StateMutationFailurePhase::DerivedProjection,
                    scope: primary_scope,
                    operation_id: primary_operation_id,
                    failed_domains,
                    recoverable_derived_publication: false,
                    invariant_violated: true,
                    cross_scope_detected: true,
                    delivery_receipt: committed.delivery_receipt.clone(),
                    message: "committed runtime state identity mismatch".into(),
                    source: None,
                }));
            }
            self.candidate.state = mutation.record.as_ref().clone();
        } else if &self.candidate.state != self.committed_state() {
            return Err(anyhow::Error::new(StateMutationPostCommitError {
                commit_certainty: StateMutationCommitCertainty::Committed,
                phase: StateMutationFailurePhase::DerivedProjection,
                scope: primary_scope,
                operation_id: primary_operation_id,
                failed_domains,
                recoverable_derived_publication: false,
                invariant_violated: true,
                cross_scope_detected: false,
                delivery_receipt: committed.delivery_receipt.clone(),
                message: "typed commit omitted a changed agent state".into(),
                source: None,
            }));
        }
        if let Some(queue) = acknowledged_queue {
            self.candidate.state.pending = queue.pending;
        }
        for message_id in &committed.effects.removed_queue_message_ids {
            self.candidate.queue.remove_by_id(message_id);
        }
        #[cfg(test)]
        if !committed.effects.queued_messages.is_empty() {
            let checkpoint = self
                .runtime
                .inner
                .queued_message_projection_checkpoint
                .lock()
                .expect("queue projection checkpoint lock poisoned")
                .take();
            if let Some(checkpoint) = checkpoint {
                checkpoint.reached.notify_one();
                checkpoint.release.notified().await;
            }
        }
        for message in &committed.effects.queued_messages {
            if self
                .candidate
                .queue
                .select(|queued| queued.id == message.id)
                .is_none()
            {
                self.candidate.queue.push(message.clone());
            }
        }
        if !committed.effects.context_episodes.is_empty()
            || !committed.effects.removed_context_episode_ids.is_empty()
        {
            if let Some(episodes) = self.episodes.as_ref() {
                let foreign_episode = committed
                    .effects
                    .context_episodes
                    .iter()
                    .any(|record| record.agent_id != primary_scope.agent_id);
                let identity_mismatch = !episodes
                    .belongs_to(&primary_scope.agent_id, primary_scope.identity_incarnation);
                match episodes.with_committed(
                    self.runtime.inner.identity_incarnation,
                    &committed.effects.context_episodes,
                    &committed.effects.removed_context_episode_ids,
                ) {
                    Ok(next) => self.episodes = next.map(Arc::new),
                    Err(error) => {
                        self.episodes = None;
                        let safety = if foreign_episode {
                            committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                            )
                        } else if identity_mismatch {
                            committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                            )
                        } else if let Some(reason) =
                            committed_publication::classify_error_unsafe_reason(&error)
                        {
                            committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                        } else {
                            committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                        };
                        if foreign_episode {
                            cross_scope_detected = true;
                        }
                        if matches!(
                            safety,
                            committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                        ) {
                            invariant_violated = true;
                        }
                        domain_failures.push(committed_publication::CommittedDomainFailure {
                            domain: committed_publication::CommittedPublicationDomain::Episodes,
                            safety,
                            reason_code: committed_publication::classify_domain_reason_code(
                                committed_publication::CommittedPublicationDomain::Episodes,
                                safety,
                                Some(&error),
                            ),
                        });
                        failed_domains.push(DerivedPublicationDomain::Episodes);
                        projection_error.get_or_insert(error);
                    }
                }
            }
        }
        if committed
            .effects
            .input_evidence_delta
            .records
            .iter()
            .any(|record| record.locator.scope != primary_scope)
            || committed
                .effects
                .input_evidence_delta
                .removals
                .iter()
                .any(|removal| removal.scope != primary_scope)
        {
            cross_scope_detected = true;
            invariant_violated = true;
        }
        if let Some(inputs) = self.input_evidence.as_ref() {
            let delta = &committed.effects.input_evidence_delta;
            let foreign_input_scope = delta
                .records
                .iter()
                .any(|record| record.locator.scope != primary_scope)
                || delta
                    .removals
                    .iter()
                    .any(|removal| removal.scope != primary_scope)
                || delta
                    .output_recall_invalidation
                    .as_ref()
                    .is_some_and(|invalidation| !invalidation.belongs_to(&primary_scope))
                || delta
                    .query_advance
                    .as_ref()
                    .is_some_and(|advance| advance.scope() != &primary_scope);
            let resident_scope_mismatch = !inputs.belongs_to(&primary_scope);
            let next = runtime_input_mandatory_roots(inputs, delta, &self.candidate.state)
                .and_then(|mandatory| {
                    if inputs.can_retain_after(delta, &mandatory) {
                        Ok(Some(Arc::clone(inputs)))
                    } else {
                        inputs
                            .with_committed(delta, mandatory)
                            .map(|next| next.map(Arc::new))
                    }
                });
            match next {
                Ok(next) => self.input_evidence = next,
                Err(error) => {
                    self.input_evidence = None;
                    let safety = if foreign_input_scope {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(
                            committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                        )
                    } else if resident_scope_mismatch {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(
                            committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                        )
                    } else if let Some(reason) =
                        committed_publication::classify_error_unsafe_reason(&error)
                    {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                    } else {
                        committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                    };
                    if foreign_input_scope {
                        cross_scope_detected = true;
                    }
                    if matches!(
                        safety,
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                    ) {
                        invariant_violated = true;
                    }
                    domain_failures.push(committed_publication::CommittedDomainFailure {
                        domain: committed_publication::CommittedPublicationDomain::InputEvidence,
                        safety,
                        reason_code: committed_publication::classify_domain_reason_code(
                            committed_publication::CommittedPublicationDomain::InputEvidence,
                            safety,
                            Some(&error),
                        ),
                    });
                    failed_domains.push(DerivedPublicationDomain::InputEvidence);
                    projection_error.get_or_insert(error);
                }
            }
        }
        #[cfg(any(test, feature = "http-test-support"))]
        if let Some(fault) = self.runtime.take_post_commit_projection_fault() {
            match fault {
                PostCommitProjectionFault::RecoverableInputEvidence => {
                    self.input_evidence = None;
                    let safety = committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts;
                    domain_failures.push(committed_publication::CommittedDomainFailure {
                        domain: committed_publication::CommittedPublicationDomain::InputEvidence,
                        safety,
                        reason_code: committed_publication::classify_domain_reason_code(
                            committed_publication::CommittedPublicationDomain::InputEvidence,
                            safety,
                            None,
                        ),
                    });
                    failed_domains.push(DerivedPublicationDomain::InputEvidence);
                    projection_error.get_or_insert_with(|| {
                        anyhow::anyhow!("injected recoverable input evidence projection fault")
                    });
                }
                PostCommitProjectionFault::CrossScopeInvariant => {
                    self.input_evidence = None;
                    let safety = committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                    );
                    domain_failures.push(committed_publication::CommittedDomainFailure {
                        domain: committed_publication::CommittedPublicationDomain::InputEvidence,
                        safety,
                        reason_code: committed_publication::classify_domain_reason_code(
                            committed_publication::CommittedPublicationDomain::InputEvidence,
                            safety,
                            None,
                        ),
                    });
                    cross_scope_detected = true;
                    invariant_violated = true;
                    failed_domains.push(DerivedPublicationDomain::InputEvidence);
                    projection_error.get_or_insert_with(|| {
                        anyhow::anyhow!("injected cross-scope post-commit invariant fault")
                    });
                }
            }
        }
        if let Some(delta) = &committed.effects.work_delta {
            let foreign_work_scope = delta.scope != primary_scope
                || delta.records.iter().any(|record| {
                    record.scope != primary_scope
                        || record.record.agent_id() != primary_scope.agent_id
                });
            let resident_scope_mismatch = self
                .work
                .as_ref()
                .is_some_and(|work| work.scope() != &primary_scope);
            match self.install_committed_work_delta(
                delta,
                committed.effects.work_delta_requires_prepared_domain,
            ) {
                Ok(()) => {}
                Err(error) => {
                    self.work = None;
                    let safety = if foreign_work_scope {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(
                            committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                        )
                    } else if resident_scope_mismatch {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(
                            committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                        )
                    } else if let Some(reason) =
                        committed_publication::classify_error_unsafe_reason(&error)
                    {
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                    } else {
                        committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                    };
                    if foreign_work_scope {
                        cross_scope_detected = true;
                    }
                    if matches!(
                        safety,
                        committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                    ) {
                        invariant_violated = true;
                    }
                    domain_failures.push(committed_publication::CommittedDomainFailure {
                        domain: committed_publication::CommittedPublicationDomain::Work,
                        safety,
                        reason_code: committed_publication::classify_domain_reason_code(
                            committed_publication::CommittedPublicationDomain::Work,
                            safety,
                            Some(&error),
                        ),
                    });
                    failed_domains.push(DerivedPublicationDomain::Work);
                    projection_error.get_or_insert(error);
                }
            }
        }
        if let Some(delta) = &committed.effects.task_delta {
            let foreign_task_scope = delta.scope != primary_scope
                || delta
                    .records
                    .iter()
                    .any(|record| record.locator.scope != primary_scope);
            let resident_scope_mismatch = self
                .tasks
                .as_ref()
                .is_some_and(|tasks| tasks.scope() != &primary_scope);
            if let Err(error) = self.install_committed_task_delta(delta) {
                self.tasks = None;
                let safety = if foreign_task_scope {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                    )
                } else if resident_scope_mismatch {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                    )
                } else if let Some(reason) =
                    committed_publication::classify_error_unsafe_reason(&error)
                {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                } else {
                    committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                };
                if foreign_task_scope {
                    cross_scope_detected = true;
                }
                if matches!(
                    safety,
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                ) {
                    invariant_violated = true;
                }
                domain_failures.push(committed_publication::CommittedDomainFailure {
                    domain: committed_publication::CommittedPublicationDomain::Task,
                    safety,
                    reason_code: committed_publication::classify_domain_reason_code(
                        committed_publication::CommittedPublicationDomain::Task,
                        safety,
                        Some(&error),
                    ),
                });
                failed_domains.push(DerivedPublicationDomain::Tasks);
                projection_error.get_or_insert(error);
            }
        }
        if let Some(delta) = &committed.effects.scheduling_delta {
            let foreign_scheduling_scope = delta.scope != primary_scope
                || delta
                    .records
                    .values()
                    .any(|record| record.locator.scope != primary_scope);
            let resident_scope_mismatch = self
                .scheduling
                .as_ref()
                .is_some_and(|scheduling| scheduling.scope() != &primary_scope);
            if let Err(error) = self.install_committed_scheduling_delta(delta) {
                self.scheduling = None;
                let safety = if foreign_scheduling_scope {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                    )
                } else if resident_scope_mismatch {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(
                        committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                    )
                } else if let Some(reason) =
                    committed_publication::classify_error_unsafe_reason(&error)
                {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(reason)
                } else {
                    committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                };
                if foreign_scheduling_scope {
                    cross_scope_detected = true;
                }
                if matches!(
                    safety,
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(_)
                ) {
                    invariant_violated = true;
                }
                domain_failures.push(committed_publication::CommittedDomainFailure {
                    domain: committed_publication::CommittedPublicationDomain::Scheduling,
                    safety,
                    reason_code: committed_publication::classify_domain_reason_code(
                        committed_publication::CommittedPublicationDomain::Scheduling,
                        safety,
                        Some(&error),
                    ),
                });
                failed_domains.push(DerivedPublicationDomain::Scheduling);
                projection_error.get_or_insert(error);
            }
        }
        #[cfg(any(test, feature = "http-test-support"))]
        {
            let hook = self
                .runtime
                .inner
                .post_commit_fault_hooks
                .lock()
                .unwrap()
                .on_install
                .clone();
            if let Some(hook) = hook {
                for injected in hook(&primary_scope, &keys[self.primary_index].operation_id) {
                    match injected {
                        committed_publication::PostCommitInjectedDomainFault::LocalDomain {
                            domain,
                            raw_error_message: _raw_error_message,
                        } => {
                            let domain: committed_publication::CommittedPublicationDomain =
                                domain.into();
                            self.clear_derived_domain(domain);
                            if domain
                                == committed_publication::CommittedPublicationDomain::CurrentReadWrites
                            {
                                // Simulate Current failing before event qualification so
                                // in-place rebuild must re-qualify committed events.
                                for event in &mut committed.effects.audit_events {
                                    event.clear_current_record_for_test();
                                }
                            }
                            let safety = if domain.is_rebuildable_domain() {
                                committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
                            } else {
                                committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                    committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                                )
                            };
                            domain_failures.push(committed_publication::CommittedDomainFailure {
                                domain,
                                safety,
                                reason_code: committed_publication::classify_domain_reason_code(
                                    domain, safety, None,
                                ),
                            });
                        }
                        committed_publication::PostCommitInjectedDomainFault::CrossScopeAck {
                            domain,
                            raw_error_message: _raw_error_message,
                        } => {
                            let domain: committed_publication::CommittedPublicationDomain =
                                domain.into();
                            self.clear_derived_domain(domain);
                            let safety = committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck,
                            );
                            domain_failures.push(committed_publication::CommittedDomainFailure {
                                domain,
                                safety,
                                reason_code: committed_publication::classify_domain_reason_code(
                                    domain, safety, None,
                                ),
                            });
                        }
                        committed_publication::PostCommitInjectedDomainFault::UnknownCommitOutcome {
                            raw_error_message: _raw_error_message,
                        } => {
                            commit_certainty =
                                committed_publication::CommittedPublicationCertainty::Unknown;
                            self.input_evidence = None;
                            let safety = committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                committed_publication::CommittedPublicationUnsafeReason::UnknownCommitOutcome,
                            );
                            domain_failures.push(committed_publication::CommittedDomainFailure {
                                domain:
                                    committed_publication::CommittedPublicationDomain::InputEvidence,
                                safety,
                                reason_code: committed_publication::classify_domain_reason_code(
                                    committed_publication::CommittedPublicationDomain::InputEvidence,
                                    safety,
                                    None,
                                ),
                            });
                        }
                        committed_publication::PostCommitInjectedDomainFault::SharedStorageError {
                            raw_error_message: _raw_error_message,
                        } => {
                            self.input_evidence = None;
                            let safety = committed_publication::CommittedPublicationDomainSafety::Unsafe(
                                committed_publication::CommittedPublicationUnsafeReason::SharedStorageOrSystemError,
                            );
                            domain_failures.push(committed_publication::CommittedDomainFailure {
                                domain:
                                    committed_publication::CommittedPublicationDomain::InputEvidence,
                                safety,
                                reason_code: committed_publication::classify_domain_reason_code(
                                    committed_publication::CommittedPublicationDomain::InputEvidence,
                                    safety,
                                    None,
                                ),
                            });
                        }
                    }
                }
            }
        }
        let operation_id = primary_operation_id.clone();
        let has_cross_scope_effects = !committed.effects.related_task_deltas.is_empty()
            || committed.effects.agent_identities.iter().any(|identity| {
                identity.agent_id != primary_scope.agent_id
                    || identity.incarnation != primary_scope.identity_incarnation
            })
            || committed
                .effects
                .tasks
                .iter()
                .any(|task| task.agent_id != primary_scope.agent_id)
            || committed
                .effects
                .agent_state
                .as_ref()
                .is_some_and(|state| state.record.id != primary_scope.agent_id);
        let scope_evidence = committed_publication::CommittedPublicationScopeEvidence {
            primary_agent_id: primary_scope.agent_id.clone(),
            primary_incarnation: primary_scope.identity_incarnation,
            owner_epoch: self.reservations[self.primary_index].owner_epoch(),
            operation_id: operation_id.clone(),
            reservation_count: self.reservations.len(),
            has_cross_scope_effects,
        };
        let facts = Arc::new(self.facts(committed.effects.as_ref().clone()));
        // Retain all authoritative installation facts before the first await
        // after SQL. Cancellation leaves a known commit for the next owner call.
        if let Err(record_error) =
            self.record_committed_facts(facts.clone(), &committed.effects, &prior_publications)
        {
            if self.runtime.is_in_startup_bootstrap() {
                let reason = committed_publication::classify_error_unsafe_reason(&record_error)
                    .unwrap_or(
                        committed_publication::CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity,
                    );
                let reason_chain = committed_publication::build_reason_chain(
                    committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                    &domain_failures,
                    committed_publication::CommittedPublicationRebuildOutcome::SkippedUnsafe,
                    Some(reason),
                    &["record_committed_facts_failed"],
                );
                let typed = committed_publication::CommittedPublicationRequiresPreparation {
                    commit_certainty,
                    phase: committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                    scope: scope_evidence,
                    failures: domain_failures,
                    rebuild_attempts: 0,
                    rebuild_outcome:
                        committed_publication::CommittedPublicationRebuildOutcome::SkippedUnsafe,
                    unsafe_reason: Some(reason),
                    obligations_preserved: false,
                    reason_chain,
                };
                tracing::error!(
                    agent_id = %primary_scope.agent_id,
                    incarnation = primary_scope.identity_incarnation,
                    operation_id = %operation_id,
                    phase = typed.phase.as_str(),
                    commit_certainty = typed.commit_certainty.as_str(),
                    disposition = "hard_failure",
                    hard_error_reason = reason.as_str(),
                    reason_chain = ?typed.reason_chain,
                    "failed to record committed runtime mutation facts"
                );
                return Err(anyhow::Error::new(typed));
            }
            return Err(anyhow::Error::new(StateMutationPostCommitError {
                commit_certainty: StateMutationCommitCertainty::Committed,
                phase: StateMutationFailurePhase::CachePublication,
                scope: primary_scope,
                operation_id: primary_operation_id,
                failed_domains: vec![DerivedPublicationDomain::CachePublication],
                recoverable_derived_publication: false,
                invariant_violated: true,
                cross_scope_detected,
                delivery_receipt: committed.delivery_receipt.clone(),
                message: "runtime mutation committed but recovery record installation failed"
                    .into(),
                source: Some(record_error),
            }));
        }
        let mut rebuild_attempts_used: u8 = 0;
        let mut final_rebuild_outcome =
            committed_publication::CommittedPublicationRebuildOutcome::NotAttempted;
        if !domain_failures.is_empty() || projection_error.is_some() {
            let mut unsafe_reason = if commit_certainty
                != committed_publication::CommittedPublicationCertainty::ConfirmedCommitted
            {
                Some(committed_publication::CommittedPublicationUnsafeReason::UnknownCommitOutcome)
            } else if self.reservations.len() != 1 || self.primary_index != 0 {
                Some(
                    committed_publication::CommittedPublicationUnsafeReason::MultiScopeReservationGroup,
                )
            } else if has_cross_scope_effects {
                Some(committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck)
            } else if self.reservations[self.primary_index].agent_id() != primary_scope.agent_id
                || self.reservations[self.primary_index].identity_incarnation()
                    != primary_scope.identity_incarnation
            {
                Some(
                    committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                )
            } else {
                domain_failures.iter().find_map(|failure| match failure.safety {
                    committed_publication::CommittedPublicationDomainSafety::Unsafe(reason) => {
                        Some(reason)
                    }
                    committed_publication::CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts => {
                        if failure.domain.is_rebuildable_domain() {
                            None
                        } else {
                            Some(committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck)
                        }
                    }
                })
            };

            let mut rebuild_attempts: u8 = 0;
            let mut rebuild_outcome =
                committed_publication::CommittedPublicationRebuildOutcome::NotAttempted;
            let mut failure_phase =
                committed_publication::CommittedPublicationPhase::DerivedDomainInstall;
            let mut extra_reason_codes: Vec<&'static str> = Vec::new();
            let mut rebuilt_in_place = false;

            let startup_bootstrap = self.runtime.is_in_startup_bootstrap();
            // Outside startup bootstrap (#5607), only pure `InputEvidence`
            // rebuildable failures rebuild in place (#5770). Other derived
            // domains (such as an unprepared `Work` snapshot) retain their
            // explicit named-preparation and reconciliation boundary.
            let allow_in_place_rebuild = startup_bootstrap
                || (!domain_failures.is_empty()
                    && domain_failures.iter().all(|failure| {
                        failure.domain
                            == committed_publication::CommittedPublicationDomain::InputEvidence
                    }));
            if allow_in_place_rebuild {
                if unsafe_reason.is_some() {
                    if startup_bootstrap {
                        rebuild_outcome =
                            committed_publication::CommittedPublicationRebuildOutcome::SkippedUnsafe;
                    }
                } else if !self
                    .runtime
                    .try_consume_startup_rebuild_budget(&operation_id)
                {
                    if startup_bootstrap {
                        rebuild_outcome =
                            committed_publication::CommittedPublicationRebuildOutcome::SkippedBudgetExhausted;
                    }
                } else {
                    rebuild_attempts = 1;
                    failure_phase =
                        committed_publication::CommittedPublicationPhase::DerivedDomainRebuild;
                    let failed_set: std::collections::BTreeSet<_> = domain_failures
                        .iter()
                        .map(|failure| failure.domain)
                        .collect();
                    match self.rebuild_committed_derived_domains_in_place(
                        &primary_scope,
                        &operation_id,
                        &failed_set,
                        changes_queue,
                        acknowledged_queue.is_some(),
                        &mut committed.effects.audit_events,
                    ) {
                        Ok(synced_queue_pending) => {
                            let rebuilt_facts =
                                Arc::new(self.facts(committed.effects.as_ref().clone()));
                            let rebuilt_known = KnownCommit::State {
                                state: rebuilt_facts.state.clone(),
                                episodes: rebuilt_facts.episodes.clone(),
                                input_evidence: rebuilt_facts.input_evidence.clone(),
                                work: rebuilt_facts.work.clone(),
                                tasks: rebuilt_facts.tasks.clone(),
                                scheduling: rebuilt_facts.scheduling.clone(),
                                runtime: Some(rebuilt_facts),
                            };
                            match self.reservations[self.primary_index]
                                .update_rebuilt_known_state(rebuilt_known, synced_queue_pending)
                            {
                                Ok(()) => {
                                    rebuild_outcome = committed_publication::CommittedPublicationRebuildOutcome::Succeeded;
                                    rebuild_attempts_used = rebuild_attempts;
                                    final_rebuild_outcome = rebuild_outcome;
                                    let domains_csv = failed_set
                                        .iter()
                                        .map(|d| d.as_str())
                                        .collect::<Vec<_>>()
                                        .join(",");
                                    let reason_chain = committed_publication::build_reason_chain(
                                        failure_phase,
                                        &domain_failures,
                                        rebuild_outcome,
                                        None,
                                        &[],
                                    );
                                    tracing::warn!(
                                        agent_id = %primary_scope.agent_id,
                                        incarnation = primary_scope.identity_incarnation,
                                        operation_id = %operation_id,
                                        phase = failure_phase.as_str(),
                                        domains = %domains_csv,
                                        commit_certainty = commit_certainty.as_str(),
                                        rebuild_attempts,
                                        rebuild_outcome = rebuild_outcome.as_str(),
                                        disposition = "rebuilt_in_place",
                                        reason_chain = ?reason_chain,
                                        startup_bootstrap,
                                        "rebuilt committed derived domains in place after post-commit publication failure"
                                    );
                                    rebuilt_in_place = true;
                                    if failed_set.contains(
                                        &committed_publication::CommittedPublicationDomain::InputEvidence,
                                    ) {
                                        self.runtime
                                            .inner
                                            .runtime_db
                                            .clear_input_preparation_failure(&primary_scope);
                                    }
                                }
                                Err(owner_error) => {
                                    let err = anyhow::Error::new(owner_error);
                                    unsafe_reason = committed_publication::classify_error_unsafe_reason(
                                            &err,
                                        )
                                        .or(Some(
                                            committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                                        ));
                                    rebuild_outcome = committed_publication::CommittedPublicationRebuildOutcome::Failed;
                                    extra_reason_codes.push("known_commit_update_failed");
                                }
                            }
                        }
                        Err(rebuild_error) => {
                            if failed_set.contains(
                                &committed_publication::CommittedPublicationDomain::InputEvidence,
                            ) {
                                if let Some(failure) = crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_preparation_error(
                                    &rebuild_error,
                                    crate::runtime_db::input_evidence_snapshot::InputPreparationFailureKind::StorageRead,
                                    Some("state_mutation.derived_domain_rebuild"),
                                    Utc::now(),
                                ) {
                                    self.runtime
                                        .inner
                                        .runtime_db
                                        .record_input_preparation_failure(&primary_scope, failure);
                                }
                            }
                            rebuild_outcome =
                                committed_publication::CommittedPublicationRebuildOutcome::Failed;
                            if let Some(reason) =
                                committed_publication::classify_error_unsafe_reason(&rebuild_error)
                            {
                                unsafe_reason = Some(reason);
                                extra_reason_codes.push(reason.as_str());
                            } else {
                                extra_reason_codes.push("derived_domain_rebuild_local_failed");
                            }
                        }
                    }
                }
            }

            if !rebuilt_in_place {
                if startup_bootstrap {
                    let reason_chain = committed_publication::build_reason_chain(
                        failure_phase,
                        &domain_failures,
                        rebuild_outcome,
                        unsafe_reason,
                        &extra_reason_codes,
                    );
                    let typed_error =
                        committed_publication::CommittedPublicationRequiresPreparation {
                            commit_certainty,
                            phase: failure_phase,
                            scope: scope_evidence,
                            failures: domain_failures,
                            rebuild_attempts,
                            rebuild_outcome,
                            unsafe_reason,
                            obligations_preserved: true,
                            reason_chain,
                        };
                    let domains_csv = typed_error.domains_csv();
                    let disposition = if typed_error.is_post_commit_quarantine_eligible(
                        &primary_scope.agent_id,
                        primary_scope.identity_incarnation,
                    ) {
                        "post_commit_quarantine_eligible"
                    } else {
                        "hard_failure"
                    };
                    tracing::warn!(
                        agent_id = %primary_scope.agent_id,
                        incarnation = primary_scope.identity_incarnation,
                        operation_id = %operation_id,
                        phase = typed_error.phase.as_str(),
                        domains = %domains_csv,
                        commit_certainty = typed_error.commit_certainty.as_str(),
                        rebuild_attempts = typed_error.rebuild_attempts,
                        rebuild_outcome = typed_error.rebuild_outcome.as_str(),
                        disposition,
                        hard_error_reason = typed_error.unsafe_reason.map(|r| r.as_str()).unwrap_or("none"),
                        reason_chain = ?typed_error.reason_chain,
                        "committed runtime mutation requires derived-domain preparation"
                    );
                    // SQL is acknowledged. Keep its exact state, queue and effects in
                    // Known recovery even if a derived domain must be prepared again.
                    return Err(anyhow::Error::new(typed_error));
                }
                // SQL is acknowledged. Keep its exact state, queue and effects in
                // Known recovery even if a derived domain must be prepared again.
                if failed_domains.is_empty() {
                    for failure in &domain_failures {
                        failed_domains.push(match failure.domain {
                            committed_publication::CommittedPublicationDomain::CurrentReadWrites
                            | committed_publication::CommittedPublicationDomain::SchedulerEvents => {
                                DerivedPublicationDomain::Current
                            }
                            committed_publication::CommittedPublicationDomain::Episodes => {
                                DerivedPublicationDomain::Episodes
                            }
                            committed_publication::CommittedPublicationDomain::InputEvidence => {
                                DerivedPublicationDomain::InputEvidence
                            }
                            committed_publication::CommittedPublicationDomain::Work => {
                                DerivedPublicationDomain::Work
                            }
                            committed_publication::CommittedPublicationDomain::Task => {
                                DerivedPublicationDomain::Tasks
                            }
                            committed_publication::CommittedPublicationDomain::Scheduling => {
                                DerivedPublicationDomain::Scheduling
                            }
                        });
                    }
                }
                failed_domains.sort();
                failed_domains.dedup();
                let non_bootstrap_commit_certainty = match commit_certainty {
                    committed_publication::CommittedPublicationCertainty::ConfirmedCommitted => {
                        StateMutationCommitCertainty::Committed
                    }
                    committed_publication::CommittedPublicationCertainty::Unknown => {
                        StateMutationCommitCertainty::Unknown
                    }
                };
                if unsafe_reason.is_some() {
                    invariant_violated = true;
                }
                if has_cross_scope_effects
                    || matches!(
                        unsafe_reason,
                        Some(
                            committed_publication::CommittedPublicationUnsafeReason::CrossScopeAck
                        )
                    )
                {
                    cross_scope_detected = true;
                    invariant_violated = true;
                }
                return Err(anyhow::Error::new(StateMutationPostCommitError {
                    commit_certainty: non_bootstrap_commit_certainty,
                    phase: StateMutationFailurePhase::DerivedProjection,
                    scope: primary_scope,
                    operation_id: primary_operation_id,
                    recoverable_derived_publication: non_bootstrap_commit_certainty
                        == StateMutationCommitCertainty::Committed
                        && !invariant_violated
                        && !cross_scope_detected
                        && !failed_domains.is_empty(),
                    failed_domains,
                    invariant_violated,
                    cross_scope_detected,
                    delivery_receipt: committed.delivery_receipt.clone(),
                    message: "runtime mutation committed; input publication requires preparation"
                        .into(),
                    source: projection_error,
                }));
            }
        }
        if committed.effects.fault == Some(TransitionFaultPoint::BeforeCacheUpdate) {
            return Err(anyhow::Error::new(StateMutationPostCommitError {
                commit_certainty: StateMutationCommitCertainty::Committed,
                phase: StateMutationFailurePhase::CachePublication,
                scope: primary_scope,
                operation_id: primary_operation_id.clone(),
                failed_domains: vec![DerivedPublicationDomain::CachePublication],
                recoverable_derived_publication: true,
                invariant_violated: false,
                cross_scope_detected: false,
                delivery_receipt: committed.delivery_receipt.clone(),
                message: format!(
                    "runtime mutation committed but publication requires reconciliation: {primary_operation_id}"
                ),
                source: None,
            }));
        }
        if let Err(install_error) = self.runtime.install_known_group(&self.reservations).await {
            if self.runtime.is_in_startup_bootstrap() {
                let reason = committed_publication::classify_error_unsafe_reason(&install_error)
                    .unwrap_or(
                        committed_publication::CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity,
                    );
                let reason_chain = committed_publication::build_reason_chain(
                    committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                    &domain_failures,
                    final_rebuild_outcome,
                    Some(reason),
                    &["install_known_group_failed"],
                );
                let typed = committed_publication::CommittedPublicationRequiresPreparation {
                    commit_certainty,
                    phase: committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                    scope: scope_evidence,
                    failures: domain_failures,
                    rebuild_attempts: rebuild_attempts_used,
                    rebuild_outcome: final_rebuild_outcome,
                    unsafe_reason: Some(reason),
                    obligations_preserved: true,
                    reason_chain,
                };
                tracing::error!(
                    agent_id = %primary_scope.agent_id,
                    incarnation = primary_scope.identity_incarnation,
                    operation_id = %operation_id,
                    phase = typed.phase.as_str(),
                    commit_certainty = typed.commit_certainty.as_str(),
                    rebuild_attempts = typed.rebuild_attempts,
                    rebuild_outcome = typed.rebuild_outcome.as_str(),
                    disposition = "hard_failure",
                    hard_error_reason = reason.as_str(),
                    reason_chain = ?typed.reason_chain,
                    "failed to install known committed mutation group during startup"
                );
                return Err(anyhow::Error::new(typed));
            }
            return Err(anyhow::Error::new(StateMutationPostCommitError {
                commit_certainty: StateMutationCommitCertainty::Committed,
                phase: StateMutationFailurePhase::CachePublication,
                scope: primary_scope,
                operation_id: primary_operation_id,
                failed_domains: vec![DerivedPublicationDomain::CachePublication],
                recoverable_derived_publication: false,
                invariant_violated: true,
                cross_scope_detected: false,
                delivery_receipt: committed.delivery_receipt.clone(),
                message: "runtime mutation committed but cache installation failed".into(),
                source: Some(install_error),
            }));
        }
        let observations = match MutationReservation::publish_all_known(&mut self.reservations) {
            Ok(observations) => observations,
            Err(publish_error) => {
                let recoverable =
                    matches!(publish_error, mutation_owner::MutationOwnerError::Replaced);
                let publish_error = anyhow::Error::new(publish_error);
                if self.runtime.is_in_startup_bootstrap() {
                    let reason = committed_publication::classify_error_unsafe_reason(&publish_error)
                        .unwrap_or(
                            committed_publication::CommittedPublicationUnsafeReason::IdentityOrBindingMismatch,
                        );
                    let reason_chain = committed_publication::build_reason_chain(
                        committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                        &domain_failures,
                        final_rebuild_outcome,
                        Some(reason),
                        &["publish_all_known_failed"],
                    );
                    let typed = committed_publication::CommittedPublicationRequiresPreparation {
                        commit_certainty,
                        phase:
                            committed_publication::CommittedPublicationPhase::KnownGroupPublication,
                        scope: scope_evidence,
                        failures: domain_failures,
                        rebuild_attempts: rebuild_attempts_used,
                        rebuild_outcome: final_rebuild_outcome,
                        unsafe_reason: Some(reason),
                        obligations_preserved: true,
                        reason_chain,
                    };
                    tracing::error!(
                        agent_id = %primary_scope.agent_id,
                        incarnation = primary_scope.identity_incarnation,
                        operation_id = %operation_id,
                        phase = typed.phase.as_str(),
                        commit_certainty = typed.commit_certainty.as_str(),
                        rebuild_attempts = typed.rebuild_attempts,
                        rebuild_outcome = typed.rebuild_outcome.as_str(),
                        disposition = "hard_failure",
                        hard_error_reason = reason.as_str(),
                        reason_chain = ?typed.reason_chain,
                        "failed to publish known committed mutation group during startup"
                    );
                    return Err(anyhow::Error::new(typed));
                }
                return Err(anyhow::Error::new(StateMutationPostCommitError {
                    commit_certainty: StateMutationCommitCertainty::Committed,
                    phase: StateMutationFailurePhase::CachePublication,
                    scope: primary_scope,
                    operation_id: primary_operation_id,
                    failed_domains: vec![DerivedPublicationDomain::CachePublication],
                    recoverable_derived_publication: recoverable,
                    invariant_violated: !recoverable,
                    cross_scope_detected: false,
                    delivery_receipt: committed.delivery_receipt.clone(),
                    message: "runtime mutation committed but publication failed".into(),
                    source: Some(publish_error),
                }));
            }
        };
        for observation in observations.into_iter().flatten() {
            trace_publication(observation.token);
        }
        self.runtime.inner.resources.notify();
        self.refresh_baseline()?;
        self.deferred_abort = None;
        if let Some(cancellation) = self.control_cancellation.take() {
            self.runtime
                .resume_saved_control_cancellation(&cancellation)?;
        }
        self.runtime.wake_task_result_probes(&committed.effects);
        strip_authoritative_effects(&mut committed.effects);
        if let Some(started) = self.measurement_started.take() {
            use crate::diagnostics::io_probe::{record_timing, TimingKind};
            let elapsed = started.elapsed();
            record_timing(TimingKind::CommitPublication, elapsed);
            if changes_events {
                record_timing(TimingKind::AuditCommitPublication, elapsed);
            }
        }
        self.measurement_started = crate::diagnostics::io_probe::start_timer();
        Ok(committed)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    fn clear_derived_domain(&mut self, domain: committed_publication::CommittedPublicationDomain) {
        match domain {
            committed_publication::CommittedPublicationDomain::SchedulerEvents => {
                self.scheduler_events = None;
            }
            committed_publication::CommittedPublicationDomain::CurrentReadWrites => {
                self.current = None;
            }
            committed_publication::CommittedPublicationDomain::Episodes => {
                self.episodes = None;
            }
            committed_publication::CommittedPublicationDomain::InputEvidence => {
                self.input_evidence = None;
            }
            committed_publication::CommittedPublicationDomain::Work => {
                self.work = None;
            }
            committed_publication::CommittedPublicationDomain::Task => {
                self.tasks = None;
            }
            committed_publication::CommittedPublicationDomain::Scheduling => {
                self.scheduling = None;
            }
        }
    }

    /// Rebuild only the failed derived domains in place from authoritative
    /// SQLite facts within one read view, verifying identity, canonical state,
    /// and scope consistency without replaying SQL or business commands (#5593).
    /// Returns `Ok(true)` if `self.candidate.state.pending` was synchronized
    /// from authoritative `queue_posture` after a queue-changing commit whose
    /// `CurrentReadWrites` failed before supplying `acknowledged_queue`.
    fn rebuild_committed_derived_domains_in_place(
        &mut self,
        scope: &super::resident_input_evidence::InputEvidenceScope,
        operation_id: &str,
        failed_domains: &std::collections::BTreeSet<
            committed_publication::CommittedPublicationDomain,
        >,
        changes_queue: bool,
        acknowledged_queue_present: bool,
        committed_audit_events: &mut [crate::runtime_db::transitions::AuditEventAck],
    ) -> Result<bool> {
        use committed_publication::CommittedPublicationDomain as Domain;
        let _ = operation_id;
        if failed_domains
            .iter()
            .any(|domain| !domain.is_rebuildable_domain())
        {
            return Err(committed_publication::CommittedRebuildStateMismatch.into());
        }
        let need_input_or_episodes = failed_domains.contains(&Domain::InputEvidence)
            || failed_domains.contains(&Domain::Episodes)
            || failed_domains.contains(&Domain::CurrentReadWrites);
        let need_current = failed_domains.contains(&Domain::CurrentReadWrites);
        let need_work = failed_domains.contains(&Domain::Work);
        let need_task = failed_domains.contains(&Domain::Task);
        let need_scheduling = failed_domains.contains(&Domain::Scheduling);

        let budget = self.runtime.inner.input_evidence_budget.clone();
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let scheduling_capture = super::resident_scheduling::SchedulingCaptureRequest::current();

        let (input_request, recent_episode_limit, current_roles) = if need_input_or_episodes {
            let version = self.runtime.inner.config_snapshot.load_full();
            let config = if version.provider_reconfig.is_some() {
                version.model_catalog.resolved_context_config(
                    &version.base_context_config,
                    self.candidate.state.model_override.as_ref(),
                )
            } else {
                version.base_context_config.clone()
            };
            let model = version
                .model_catalog
                .effective_model(self.candidate.state.model_override.as_ref());
            let history =
                super::turn::context_history_preparation(&self.candidate.state.id, &model);
            let (roots, req_records, req_bytes) = self.context_input_evidence_policy()?;
            let mut request = super::context_capture::context_input_evidence_request(
                &self.candidate.state,
                None,
                &config,
                history,
                roots,
                req_records,
                req_bytes,
            )?;
            super::scheduler::include_scheduler_brief_window(&mut request.windows);
            let input_roles = self.owner_input_query_roles()?;
            if request.query.is_some()
                || input_roles.selection
                    != super::resident_input_evidence::InputQuerySelection::default()
            {
                let query = request.query.get_or_insert_with(|| {
                    super::resident_input_evidence::InputQueryRead {
                        selection: Default::default(),
                        ledger: budget.clone(),
                    }
                });
                for key in &input_roles.selection.required_keys {
                    query.selection.required_keys.insert(key.clone());
                }
                if let Some(after) = input_roles.selection.birth_after {
                    query.selection.birth_after = Some(
                        query
                            .selection
                            .birth_after
                            .map_or(after, |old| old.min(after)),
                    );
                }
            }
            use super::resident_input_evidence::InputEvidenceFamily as Family;
            if let Some(turn) = &self.candidate.state.current_turn_id {
                request.insert_admitted_root(Family::Turn, turn)?;
            }
            if let Some(binding) = &self.candidate.state.current_execution_binding {
                request.insert_admitted_root(Family::Message, &binding.source_message_id)?;
                request.insert_admitted_root(Family::Turn, &binding.turn_id)?;
                if let Some(attempt) = &binding.activation_id {
                    request.insert_admitted_root(Family::Attempt, attempt)?;
                }
                if let Some(work) = &binding.work_item_id {
                    request.insert_admitted_root(Family::WorkExecution, work)?;
                }
            }
            let current_roles = self.runtime.inner.current_queries.snapshot(
                scope,
                self.reservations[self.primary_index].owner_epoch(),
                None,
                &budget,
            )?;
            (
                Some(request),
                config.recent_episode_candidates,
                Some(current_roles),
            )
        } else {
            (None, 0, None)
        };

        let work_request = need_work
            .then(|| self.owner_work_load_request())
            .transpose()?;
        let task_request = need_task
            .then(|| self.owner_task_load_request().map(|(req, _material)| req))
            .transpose()?;
        let scheduling_request = (need_scheduling && !need_input_or_episodes).then(|| {
            crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                capture: scheduling_capture.clone(),
                record_limit,
                byte_limit,
            }
        });

        let candidate_state = &self.candidate.state;
        let sync_pending = changes_queue && !acknowledged_queue_present;
        let (
            rebuilt_input,
            rebuilt_current,
            rebuilt_work,
            rebuilt_task,
            rebuilt_scheduling,
            authoritative_queue_posture,
        ) = self.runtime.inner.runtime_db.read_for_preparation(|tx| {
            let durable =
                crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                    .scope_facts()?;
            let Some(identity) = durable.identity.as_ref() else {
                return Err(RuntimeMutationIdentityRetired {
                    agent_id: scope.agent_id.clone(),
                    expected_incarnation: scope.identity_incarnation,
                    actual_incarnation: 0,
                    status: crate::types::AgentRegistryStatus::Deleted,
                }
                .into());
            };
            if identity.agent_id != scope.agent_id
                || identity.incarnation != scope.identity_incarnation
                || identity.status != crate::types::AgentRegistryStatus::Active
            {
                return Err(RuntimeMutationIdentityRetired {
                    agent_id: scope.agent_id.clone(),
                    expected_incarnation: scope.identity_incarnation,
                    actual_incarnation: identity.incarnation,
                    status: identity.status.clone(),
                }
                .into());
            }
            let durable_state = durable
                .state
                .as_ref()
                .ok_or(committed_publication::CommittedRebuildStateMismatch)?;
            if durable.control_revision.is_none() {
                return Err(committed_publication::CommittedRebuildStateMismatch.into());
            }
            let queue_posture =
                crate::runtime_db::current_query::queue_posture_tx(tx, &scope.agent_id)?;
            let state_matches = if sync_pending {
                let mut expected = candidate_state.clone();
                expected.pending = queue_posture.pending;
                durable_state.as_ref() == &expected
            } else {
                durable_state.as_ref() == candidate_state
            };
            if !state_matches {
                return Err(committed_publication::CommittedRebuildStateMismatch.into());
            }

            #[cfg(any(test, feature = "http-test-support"))]
            {
                let hook = self
                    .runtime
                    .inner
                    .post_commit_fault_hooks
                    .lock()
                    .unwrap()
                    .on_rebuild
                    .clone();
                if let Some(hook) = hook {
                    match hook(scope, operation_id, 1) {
                        committed_publication::PostCommitInjectedRebuildFault::AllowRebuild => {}
                        committed_publication::PostCommitInjectedRebuildFault::LocalRebuildFailure {
                            raw_error_message,
                        } => {
                            return Err(anyhow::anyhow!("{raw_error_message}"));
                        }
                        committed_publication::PostCommitInjectedRebuildFault::SharedStorageFailure {
                            raw_error_message,
                        } => {
                            return Err(anyhow::Error::new(rusqlite::Error::SqliteFailure(
                                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                                Some(raw_error_message),
                            )));
                        }
                        committed_publication::PostCommitInjectedRebuildFault::IdentityMismatchFailure {
                            raw_error_message,
                        } => {
                            return Err(anyhow::Error::new(RuntimeMutationIdentityRetired {
                                agent_id: scope.agent_id.clone(),
                                expected_incarnation: scope.identity_incarnation,
                                actual_incarnation: scope.identity_incarnation + 1,
                                status: crate::types::AgentRegistryStatus::Active,
                            })
                            .context(raw_error_message));
                        }
                    }
                }
            }

            let rebuilt_input = if let Some(request) = input_request.as_ref() {
                let prepared =
                    crate::runtime_db::input_preparation::load_input_with_scheduling_tx(
                        tx,
                        scope,
                        durable_state.as_ref(),
                        request,
                        recent_episode_limit,
                        &budget,
                        &scheduling_capture,
                        super::versioned_domain::ScopeLiveness::ActiveOnly,
                    )?;
                if prepared.facts.identity != durable.identity
                    || prepared.facts.state != durable.state
                    || prepared.facts.control_revision != durable.control_revision
                {
                    return Err(committed_publication::CommittedRebuildStateMismatch.into());
                }
                Some(prepared)
            } else {
                None
            };

            let rebuilt_current = if let (Some(request), Some(roles)) =
                (input_request.as_ref(), current_roles.as_ref())
            {
                if need_current || roles.has_live_roles() {
                    let query = crate::runtime_db::current_query::prepare(
                        tx,
                        scope,
                        Some(roles.selection()),
                        &budget,
                        (request.byte_limit, request.record_limit),
                    )?;
                    Some(Arc::new(
                        crate::runtime_db::current_read_writes::CommittedCurrentWrites::prepared_query(
                            query,
                        ),
                    ))
                } else {
                    None
                }
            } else {
                None
            };

            if need_current {
                for event in committed_audit_events.iter_mut() {
                    if let Err(err) = crate::runtime_db::current_read_writes::CommittedCurrentWrites::qualify_committed_event_from_tx(
                        tx,
                        scope,
                        &budget,
                        event,
                    ) {
                        if committed_publication::classify_error_unsafe_reason(&err).is_some() {
                            return Err(err);
                        }
                        return Err(
                            committed_publication::CommittedNotificationQualificationMismatch
                                .into(),
                        );
                    }
                }
            }

            let rebuilt_work = if let Some(request) = work_request.as_ref() {
                let prepared = crate::runtime_db::work_snapshot::load_work_domain_snapshot_tx(
                    tx, scope, request,
                )?
                .require_current()?;
                if prepared.facts.identity != durable.identity
                    || prepared.facts.state != durable.state
                    || prepared.facts.control_revision != durable.control_revision
                {
                    return Err(committed_publication::CommittedRebuildStateMismatch.into());
                }
                Some(prepared.resident.with_budget(budget.clone())?)
            } else {
                None
            };

            let rebuilt_task = if let Some(request) = task_request.as_ref() {
                let prepared = crate::runtime_db::task_snapshot::load_task_domain_snapshot_tx(
                    tx, scope, request,
                )?
                .require_current()?;
                if prepared.facts.identity != durable.identity
                    || prepared.facts.state != durable.state
                    || prepared.facts.control_revision != durable.control_revision
                {
                    return Err(committed_publication::CommittedRebuildStateMismatch.into());
                }
                Some(prepared.resident.with_budget(budget.clone())?)
            } else {
                None
            };

            let rebuilt_scheduling = if let Some(request) = scheduling_request.as_ref() {
                let prepared =
                    crate::runtime_db::scheduling_snapshot::load_scheduling_domain_snapshot_tx(
                        tx, scope, request, &budget,
                    )?
                    .require_current()?;
                if prepared.facts.identity != durable.identity
                    || prepared.facts.state != durable.state
                    || prepared.facts.control_revision != durable.control_revision
                {
                    return Err(committed_publication::CommittedRebuildStateMismatch.into());
                }
                Some(prepared.resident)
            } else {
                None
            };

            Ok((
                rebuilt_input,
                rebuilt_current,
                rebuilt_work,
                rebuilt_task,
                rebuilt_scheduling,
                queue_posture,
            ))
        })?;

        if let Some(prepared) = rebuilt_input {
            let inputs = Arc::new(prepared.inputs.with_budget(budget.clone())?);
            let mut queue = prepared
                .queue
                .ok_or(committed_publication::CommittedRebuildStateMismatch)?;
            queue.retain_resident_envelopes(&self.candidate.queue);
            self.episodes = Some(Arc::new(prepared.episodes));
            self.input_evidence = Some(inputs);
            self.scheduling = Some(prepared.scheduling);
            self.queue_posture = Some(prepared.queue_posture);
            if sync_pending {
                self.candidate.state.pending = authoritative_queue_posture.pending;
                self.candidate.queue = queue;
            }
        }
        if let Some(current) = rebuilt_current {
            self.current = Some(current);
        }
        if let Some(work) = rebuilt_work {
            self.work = Some(Arc::new(work));
        }
        if let Some(tasks) = rebuilt_task {
            self.tasks = Some(Arc::new(tasks));
        }
        if let Some(scheduling) = rebuilt_scheduling {
            self.scheduling = Some(Arc::new(scheduling));
        }

        // Verify every rebuilt domain matches the committed `(agent_id, incarnation)`.
        for domain in failed_domains {
            let valid = match domain {
                Domain::InputEvidence => self
                    .input_evidence
                    .as_ref()
                    .is_some_and(|inputs| inputs.belongs_to(scope)),
                Domain::Episodes => self.episodes.as_ref().is_some_and(|episodes| {
                    episodes.belongs_to(&scope.agent_id, scope.identity_incarnation)
                }),
                Domain::Work => self.work.as_ref().is_some_and(|work| work.scope() == scope),
                Domain::Task => self
                    .tasks
                    .as_ref()
                    .is_some_and(|tasks| tasks.scope() == scope),
                Domain::Scheduling => self
                    .scheduling
                    .as_ref()
                    .is_some_and(|scheduling| scheduling.scope() == scope),
                Domain::CurrentReadWrites => {
                    self.current
                        .as_ref()
                        .is_none_or(|current| !current.has_foreign_scope(scope))
                        && committed_audit_events
                            .iter()
                            .all(|event| event.current_record().is_some())
                }
                Domain::SchedulerEvents => false,
            };
            if !valid {
                return Err(committed_publication::CommittedRebuildStateMismatch.into());
            }
        }
        Ok(sync_pending)
    }

    pub(in crate::runtime) fn capture_published_root(
        &self,
    ) -> Result<Arc<super::resident_state::AgentSnapshot>> {
        let root = self
            .runtime
            .inner
            .mutation_owner
            .capture()?
            .ok_or_else(|| anyhow!("runtime state has not been published"))?;
        anyhow::ensure!(
            root.state.as_ref() == &self.candidate.state,
            "context capture cannot observe a private state candidate"
        );
        Ok(root)
    }

    #[cfg(all(test, holon_lib_test_shard = "a"))]
    pub(super) fn capture_context(
        &self,
        episode_limit: usize,
    ) -> Result<super::resident_state::CapturedAgentContext> {
        self.capture_published_root()?
            .capture_context(episode_limit)
    }

    pub(super) fn capture_work(
        &self,
        request: &super::resident_work::WorkCaptureRequest,
    ) -> Result<super::resident_work::CapturedWork> {
        self.capture_work_with_state(request)
            .map(|(_, _, work)| work)
    }

    pub(super) fn capture_work_with_state(
        &self,
        request: &super::resident_work::WorkCaptureRequest,
    ) -> Result<(
        mutation_owner::PublicationToken,
        Arc<AgentState>,
        super::resident_work::CapturedWork,
    )> {
        let root = self.capture_published_root()?;
        let work = root
            .work
            .as_ref()
            .ok_or(super::resident_work::WorkReadError::IncompleteLive)?
            .capture(request)?;
        anyhow::ensure!(
            work.scope == self.input_evidence_scope(),
            "Work capture scope differs"
        );
        Ok((root.token, root.state.clone(), work))
    }

    pub(super) async fn commit_episode_memory(
        &mut self,
        command: &crate::runtime_db::episode_memory::EpisodeMemoryTransitionCommand,
    ) -> Result<crate::runtime_db::episode_memory::EpisodeMemoryReceipt> {
        use crate::runtime_db::episode_memory::EpisodeMemoryCommit;
        let operation_id = crate::ids::audit_event_id();
        let witness = super::mutation_witness::MutationWitness::episode_memory(
            operation_id.clone(),
            command,
        )?;
        let db = self.runtime.inner.runtime_db.clone();
        let mut receipt = None;
        let commit = self
            .commit_transition_inner(operation_id, Some(witness), || {
                match db.commit_episode_memory(command)? {
                    EpisodeMemoryCommit::Applied {
                        receipt: saved,
                        mut transition,
                        episode,
                    } => {
                        receipt = Some(saved);
                        transition.effects.context_episodes.extend(episode);
                        Ok(transition)
                    }
                    EpisodeMemoryCommit::Replayed { receipt: saved } => {
                        // Return the original result without reinstalling its old candidate.
                        receipt = Some(saved);
                        Ok(TransitionCommit::default())
                    }
                }
            })
            .await?;
        self.runtime.apply_transition_commit(commit).await;
        receipt.ok_or_else(|| anyhow!("episode commit omitted its original result"))
    }

    pub(super) async fn commit_control(
        &mut self,
        prepared: &super::control::PreparedRuntimeControl,
    ) -> Result<crate::runtime_db::control_transition::ControlReceipt> {
        use crate::runtime_db::control_transition::ControlCommit;
        let command = &prepared.command;
        let saved = SavedControlCancellation {
            key: command.key().clone(),
            digest: command.command_digest().to_owned(),
            owner_epoch: self.reservations[self.primary_index].owner_epoch(),
            facts: prepared.cancellation.clone(),
        };
        let operation_id = crate::ids::audit_event_id();
        let witness = super::mutation_witness::MutationWitness::control(
            operation_id.clone(),
            command,
            saved.facts.clone(),
            saved.owner_epoch,
        )?;
        let work_request = self.owner_work_load_request()?;
        let (task_request, _task_request_budget) = self.owner_task_load_request()?;
        let task_ledger = self.runtime.inner.input_evidence_budget.clone();
        let input_query_source = self.owner_input_query_source()?;
        let current_query_source = self.owner_current_query_source()?;
        let db = self.runtime.inner.runtime_db.clone();
        let mut receipt = None;
        // Read-only preparation may refuse before any original attempt exists.
        // Only an admitted attempt owns a retained cancellation responsibility.
        self.runtime.inner.control_cancellations.retain_prepared(
            &saved.key,
            &saved.digest,
            saved.owner_epoch,
            saved.facts.clone(),
        )?;
        self.control_cancellation = Some(saved.clone());
        if command.invocation().action == ControlAction::Stop {
            self.candidate.current_run_abort = None;
        }
        let result = self
            .commit_transition_inner(operation_id, Some(witness), || {
                match db.commit_control_with_input_query(
                    command,
                    &work_request,
                    &task_request,
                    &task_ledger,
                    input_query_source.as_ref(),
                    current_query_source.as_ref(),
                )? {
                    ControlCommit::Applied {
                        receipt: original,
                        delta,
                    } => {
                        validate_control_publication(&delta, &saved.key.agent_id)?;
                        receipt = Some(original);
                        Ok(delta.transition)
                    }
                    ControlCommit::Replayed { receipt: original } => {
                        receipt = Some(original);
                        Ok(TransitionCommit::default())
                    }
                }
            })
            .await;
        match result {
            Ok(commit) => {
                if !commit.applied {
                    self.runtime.inner.control_cancellations.release_prepared(
                        &saved.key,
                        &saved.digest,
                        saved.owner_epoch,
                    )?;
                }
                self.runtime.apply_transition_commit(commit).await;
                receipt.ok_or_else(|| anyhow!("Control commit omitted its original result"))
            }
            Err(error) => {
                if persistence_certainty(&error)
                    == Some(PersistenceCertainty::DefinitelyNotCommitted)
                {
                    self.runtime.inner.control_cancellations.release_prepared(
                        &saved.key,
                        &saved.digest,
                        saved.owner_epoch,
                    )?;
                }
                Err(error)
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn unprepare_input_evidence_fixture(&mut self) -> Result<()> {
        self.input_evidence = None;
        self.install_transient().await
    }

    pub(super) async fn install_transient(&mut self) -> Result<()> {
        anyhow::ensure!(
            &self.candidate.state == self.committed_state(),
            "transient installation cannot change durable agent state"
        );
        self.publish_installed_state().await
    }

    pub(super) async fn reconcile_unclaimable_queue_source(
        &mut self,
        message_id: &str,
    ) -> Result<bool> {
        let scope = self.input_evidence_scope();
        let Some((state, queue)) = self.runtime.inner.runtime_db.read_for_preparation(|tx| {
            let still_pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND message_id=?2
                 AND status IN ('queued','interrupted'))",
                rusqlite::params![scope.agent_id, message_id],
                |row| row.get(0),
            )?;
            if still_pending {
                return Ok(None);
            }
            let facts =
                crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                    .scope_facts()?;
            anyhow::ensure!(
                facts.identity.is_some_and(|identity| {
                    identity.incarnation == scope.identity_incarnation
                        && identity.status == crate::types::AgentRegistryStatus::Active
                }),
                "Queue repair identity changed"
            );
            let state = facts.state.context("Queue repair requires durable State")?;
            let queue = crate::runtime_db::current_query::queue_posture_tx(tx, &scope.agent_id)?;
            Ok(Some((state, queue)))
        })?
        else {
            return Ok(false);
        };
        let mut state = crate::runtime_db::context_inputs::own_state(state)?;
        state.pending = self.committed_state().pending;
        anyhow::ensure!(
            &state == self.committed_state(),
            "Queue repair control State changed"
        );
        state.pending = queue.pending;
        if self
            .candidate
            .queue
            .select(|entry| entry.id == message_id)
            .is_none()
        {
            return Ok(true);
        }
        anyhow::ensure!(
            self.candidate.queue.len().checked_sub(1) == Some(queue.pending),
            "Queue repair found another pending membership change"
        );
        self.candidate.queue.remove_by_id(message_id);
        self.queue_posture = Some(queue);
        self.current = None;
        self.install_durable_readback(state).await?;
        Ok(true)
    }

    pub(super) async fn install_durable_readback(&mut self, state: AgentState) -> Result<()> {
        self.candidate.state = state;
        self.publish_installed_state().await
    }

    async fn publish_installed_state(&mut self) -> Result<()> {
        self.validate_candidate_identity()?;
        MutationReservation::begin_all(&mut self.reservations, crate::ids::audit_event_id())?;
        let facts = Arc::new(self.facts(Default::default()));
        self.record_committed_facts(facts.clone(), &Default::default(), &[])?;
        self.runtime.install_known_group(&self.reservations).await?;
        let observations = MutationReservation::publish_all_known(&mut self.reservations)?;
        for observation in observations.into_iter().flatten() {
            trace_publication(observation.token);
        }
        self.runtime.inner.resources.notify();
        self.refresh_baseline()?;
        self.deferred_abort = None;
        Ok(())
    }

    // A caller that owns a committed operation may finish its saved installation
    // without releasing the reservation or guessing the result of unknown SQL.
    pub(super) async fn reconcile_known_commit(&mut self) -> Result<bool> {
        let known = match MutationReservation::validate_group_known(&self.reservations) {
            Ok(known) => known,
            Err(mutation_owner::MutationOwnerError::NeedsReconcile(_)) => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if known.iter().all(Option::is_none) {
            return Ok(false);
        }
        self.runtime
            .reconcile_reserved_mutations(&mut self.reservations)
            .await?;
        for (metadata, saved) in self.metadata.iter_mut().zip(known) {
            if let Some(KnownCommit::Metadata(facts)) = saved {
                *metadata = Some(facts);
            }
        }
        self.candidate = Box::new(self.runtime.inner.agent.lock().await.clone());
        let root = self.runtime.inner.mutation_owner.capture()?;
        self.episodes = root.as_ref().and_then(|root| root.episodes.clone());
        self.input_evidence = root.as_ref().and_then(|root| root.input_evidence.clone());
        self.current = root.as_ref().and_then(|root| root.current.clone());
        self.queue_posture = root.as_ref().and_then(|root| root.queue_posture);
        self.scheduler_events = root.as_ref().and_then(|root| root.scheduler_events);
        self.work = root.as_ref().and_then(|root| root.work.clone());
        self.tasks = root.as_ref().and_then(|root| root.tasks.clone());
        self.scheduling = root.as_ref().and_then(|root| root.scheduling.clone());
        self.refresh_baseline()?;
        self.deferred_abort = None;
        self.control_cancellation = None;
        Ok(true)
    }

    fn validate_candidate_identity(&self) -> Result<()> {
        let agent_id = self.runtime.inner.mutation_owner.agent_id();
        anyhow::ensure!(
            self.candidate.state.id == agent_id && self.base.state.id == agent_id,
            "cannot write agent state for `{}` through storage scoped to `{agent_id}`",
            self.candidate.state.id
        );
        Ok(())
    }

    fn record_committed_facts(
        &mut self,
        facts: Arc<RuntimeMutationFacts>,
        effects: &crate::runtime_db::transitions::PostCommitEffects,
        prior_publications: &[Option<Arc<super::mutation_owner::PostureObservation>>],
    ) -> Result<()> {
        for delta in &effects.related_task_deltas {
            anyhow::ensure!(
                self.reservations
                    .iter()
                    .enumerate()
                    .any(|(index, reservation)| {
                        index != self.primary_index
                            && delta.scope.agent_id == reservation.agent_id()
                            && delta.scope.identity_incarnation
                                == reservation.identity_incarnation()
                    }),
                "related Task delta has no reserved owner"
            );
        }
        let mut read_facts = vec![None; self.reservations.len()];
        let known =
            self.reservations
                .iter()
                .enumerate()
                .map(|(index, reservation)| {
                    if index == self.primary_index {
                        return Ok(KnownCommit::State {
                            state: facts.state.clone(),
                            episodes: facts.episodes.clone(),
                            input_evidence: facts.input_evidence.clone(),
                            work: facts.work.clone(),
                            tasks: facts.tasks.clone(),
                            scheduling: facts.scheduling.clone(),
                            runtime: Some(facts.clone()),
                        });
                    }
                    if let Some(member) = self
                        .task_stop_readonly
                        .iter()
                        .find(|member| member.target().scope.agent_id == reservation.agent_id())
                    {
                        anyhow::ensure!(
                            !effects
                                .agent_identities
                                .iter()
                                .any(|identity| identity.agent_id == reservation.agent_id())
                                && effects
                                    .agent_state
                                    .as_ref()
                                    .is_none_or(|state| state.record.id != reservation.agent_id())
                                && !effects
                                    .tasks
                                    .iter()
                                    .any(|task| task.agent_id == reservation.agent_id())
                                && !effects.related_task_deltas.iter().any(|delta| {
                                    delta.scope.agent_id == reservation.agent_id()
                                }),
                            "initial Stop cannot mutate its readonly child"
                        );
                        return Ok(member.known());
                    }
                    let mut metadata = self.metadata[index]
                        .as_ref()
                        .ok_or_else(|| anyhow!("related runtime metadata snapshot is missing"))?
                        .as_ref()
                        .clone();
                    if let Some(identity) = effects
                        .agent_identities
                        .iter()
                        .find(|identity| identity.agent_id == reservation.agent_id())
                    {
                        anyhow::ensure!(
                            identity.incarnation == reservation.identity_incarnation(),
                            "committed related identity incarnation mismatch"
                        );
                        metadata.identity = Some(Arc::new(identity.clone()));
                    }
                    let deltas = effects
                        .related_task_deltas
                        .iter()
                        .filter(|delta| delta.scope.agent_id == reservation.agent_id())
                        .collect::<Vec<_>>();
                    if !deltas.is_empty() {
                        anyhow::ensure!(
                            metadata.identity.as_ref().is_some_and(|identity| {
                                identity.incarnation == reservation.identity_incarnation()
                                    && identity.status == crate::types::AgentRegistryStatus::Active
                            }),
                            "related Task delta requires its active identity"
                        );
                        let prior = prior_publications
                            .get(index)
                            .context("related Task publication was not frozen")?
                            .as_ref();
                        let mut tasks = prior.and_then(|root| root.tasks.clone());
                        for delta in deltas {
                            if delta.prepared_base.is_none()
                                && tasks.as_ref().is_some_and(|tasks| {
                                    resident_behind_committed_delta(
                                        tasks.coverage().revision,
                                        delta.base_revision,
                                    )
                                })
                            {
                                // A concurrent committed write advanced this
                                // related Task domain past the frozen
                                // publication. SQL is already committed truth,
                                // so drop the stale resident; the related owner
                                // re-prepares from SQL instead of failing the
                                // committed publication.
                                tasks = None;
                                continue;
                            }
                            tasks = tasks
                                .as_ref()
                                .map(|tasks| tasks.with_committed(delta).map(Arc::new))
                                .transpose()?;
                        }
                        read_facts[index] = Some(super::mutation_owner::StateReadFacts {
                            queue_posture: prior.and_then(|root| root.queue_posture),
                            scheduler_events: prior.and_then(|root| root.scheduler_events),
                        });
                        return Ok(KnownCommit::State {
                            state: metadata
                                .state
                                .clone()
                                .context("related Task owner has no State")?,
                            episodes: prior.and_then(|root| root.episodes.clone()),
                            input_evidence: prior.and_then(|root| root.input_evidence.clone()),
                            work: prior.and_then(|root| root.work.clone()),
                            tasks,
                            scheduling: prior.and_then(|root| root.scheduling.clone()),
                            runtime: None,
                        });
                    }
                    Ok(KnownCommit::Metadata(Arc::new(metadata)))
                })
                .collect::<Result<Vec<_>>>()?;
        let metadata = known
            .iter()
            .enumerate()
            .map(|(index, known)| match known {
                KnownCommit::Metadata(facts) => Some(facts.clone()),
                KnownCommit::State { .. } => self.metadata[index].clone(),
            })
            .collect();
        MutationReservation::committed_all_with_read_facts(
            &mut self.reservations,
            known.into_iter().zip(read_facts).collect(),
        )?;
        self.metadata = metadata;
        Ok(())
    }

    pub(super) async fn restore_bootstrap_replay_message(
        &mut self,
        storage: &AppStorage,
        message: &MessageEnvelope,
    ) -> Result<()> {
        if self
            .candidate
            .queue
            .peek_next_matching(|queued| queued.id == message.id)
            .is_none()
        {
            self.candidate.queue.push(message.clone());
        }
        let queued_messages = self.candidate.queue.len();
        anyhow::ensure!(
            self.candidate.state.pending == queued_messages,
            "bootstrap replay queue differs from the committed Queue count"
        );
        scheduler_executor::apply_bootstrap_recovered_projection(
            &mut self.candidate.state,
            scheduler_executor::BootstrapRecoveryFacts { queued_messages },
        );
        self.persist_state(storage).await
    }

    fn facts(
        &self,
        mut effects: crate::runtime_db::transitions::PostCommitEffects,
    ) -> RuntimeMutationFacts {
        // The authoritative domain/queue already own the exact allocations.
        // Recovery notifications retain only their original event responsibility.
        strip_input_evidence_payloads(&mut effects);
        RuntimeMutationFacts {
            owner_epoch: self.reservations[self.primary_index].owner_epoch(),
            state: if &self.candidate.state == self.committed_state() {
                self.base.state.clone()
            } else {
                Arc::new(self.candidate.state.clone())
            },
            episodes: self.episodes.clone(),
            input_evidence: self.input_evidence.clone(),
            work: self.work.clone(),
            tasks: self.tasks.clone(),
            scheduling: self.scheduling.clone(),
            queue: self.candidate.queue.clone(),
            queue_posture: self.queue_posture,
            scheduler_events: self.scheduler_events,
            current: self.current.clone(),
            current_run_abort: self.candidate.current_run_abort.clone(),
            deferred_abort: self.deferred_abort.clone(),
            control_cancellation: self.control_cancellation.clone(),
            effects,
            recovered_install: None,
            plan_preparation: self.plan_preparation.clone(),
        }
    }
}

/// A committed delta's base revision was read inside the SQL transaction that
/// just acknowledged it. A base newer than this owner's resident projection
/// proves a concurrent committed mutation advanced the domain after the
/// projection was captured: the delta is not stale, the resident is.
pub(super) fn resident_behind_committed_delta(
    resident_revision: u64,
    delta_base_revision: u64,
) -> bool {
    delta_base_revision > resident_revision
}

fn runtime_input_mandatory_roots(
    inputs: &super::resident_input_evidence::ResidentInputEvidence,
    delta: &super::resident_input_evidence::CommittedInputEvidenceDelta,
    state: &AgentState,
) -> Result<std::collections::BTreeSet<super::resident_input_evidence::InputEvidenceKey>> {
    use super::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key};
    let mut roots = std::collections::BTreeSet::new();
    if let Some(turn_id) = &state.current_turn_id {
        roots.insert(Key::new(Family::Turn, turn_id));
    }
    if let Some(binding) = &state.current_execution_binding {
        roots.insert(Key::new(Family::Message, &binding.source_message_id));
        roots.insert(Key::new(Family::Turn, &binding.turn_id));
        if let Some(id) = &binding.activation_id {
            roots.insert(Key::new(Family::Attempt, id));
        }
        if let Some(id) = &binding.work_item_id {
            roots.insert(Key::new(Family::WorkExecution, id));
        }
    }
    roots.extend(inputs.nonterminal_execution_roots_after(delta)?);
    Ok(roots)
}

fn strip_input_evidence_payloads(effects: &mut crate::runtime_db::transitions::PostCommitEffects) {
    effects.current_read_writes = None;
    effects.current_queue_write_ids.clear();
    effects.input_evidence_delta = Default::default();
    effects.messages.clear();
    effects.queued_messages.clear();
    effects.turns.clear();
    effects.tool_executions.clear();
    effects.briefs.clear();
    effects.transcript_entries.clear();
    effects.execution_protocol = None;
    effects.work_items.clear();
    effects.work_delta = None;
    effects.work_delta_requires_prepared_domain = false;
    effects.work_input_preparation = None;
    effects.task_delta = None;
    effects.task_delta_requires_prepared_domain = false;
    effects.task_write_keys.clear();
    effects.task_observation_keys.clear();
    effects.scheduling_delta = None;
    effects.scheduling_delta_requires_prepared_domain = false;
    effects.scheduling_write_keys.clear();
}

fn strip_authoritative_effects(effects: &mut crate::runtime_db::transitions::PostCommitEffects) {
    strip_input_evidence_payloads(effects);
    effects.agent_state = None;
    effects.queued_messages.clear();
    effects.removed_queue_message_ids.clear();
    effects.work_items.clear();
    effects.tasks.clear();
    effects.timers.clear();
    effects.external_triggers.clear();
    effects.agent_identities.clear();
    effects.context_episodes.clear();
    effects.removed_context_episode_ids.clear();
}

impl RuntimeHandle {
    pub(crate) async fn prepare_external_input_facts(
        &self,
        reservation: &MutationReservation,
        state: Arc<AgentState>,
        episodes: Option<Arc<super::resident_state::ResidentEpisodes>>,
        input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
    ) -> Result<RuntimeMutationFacts> {
        reservation.validate_owner(&self.inner.mutation_owner, "prepare_external_input_facts")?;
        anyhow::ensure!(
            state.id == reservation.agent_id(),
            "external input state scope differs"
        );
        let agent = self.inner.agent.lock().await;
        anyhow::ensure!(
            agent.state == *state,
            "external input preparation saw a different runtime state"
        );
        let root = reservation.capture_ready_snapshot()?;
        Ok(RuntimeMutationFacts {
            owner_epoch: reservation.owner_epoch(),
            state,
            episodes,
            input_evidence,
            work: reservation.prepared_work_for_state_only_commit()?,
            tasks: reservation.prepared_tasks_for_state_only_commit()?,
            scheduling: reservation.prepared_scheduling_for_state_only_commit()?,
            current: None,
            queue: agent.queue.clone(),
            queue_posture: root.as_ref().and_then(|root| root.queue_posture),
            scheduler_events: root.and_then(|root| root.scheduler_events),
            plan_preparation: None,
            current_run_abort: agent.current_run_abort.clone(),
            deferred_abort: None,
            control_cancellation: None,
            effects: Default::default(),
            recovered_install: None,
        })
    }

    pub(crate) async fn prepare_original_child_binding_facts(
        &self,
        reservation: &MutationReservation,
        state: Arc<AgentState>,
        episodes: Option<Arc<super::resident_state::ResidentEpisodes>>,
        input_evidence: Option<Arc<super::resident_input_evidence::ResidentInputEvidence>>,
    ) -> Result<RuntimeMutationFacts> {
        let mut facts = self
            .prepare_external_input_facts(reservation, state, episodes, input_evidence)
            .await?;
        // The binding writer changes only its original Task. Its sparse
        // recovery preserves this held Current publication, never a readback.
        facts.current = reservation
            .capture_ready_snapshot()?
            .and_then(|root| root.current.clone());
        Ok(facts)
    }

    #[cfg(test)]
    pub(crate) async fn commit_input_evidence<T: Send + 'static>(
        &self,
        operation_id: String,
        commit: impl FnOnce(
                &super::resident_input_evidence::InputEvidenceScope,
            )
                -> Result<crate::runtime_db::input_evidence_writes::InputEvidenceCommit<T>>
            + Send
            + 'static,
    ) -> Result<T> {
        let admission = self.execution_admission_lease()?;
        let runtime = self.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        self.spawn_owned_mutation(async move {
            let _admission = admission;
            let result = async {
                let mut mutation = runtime.begin_mutation().await?;
                mutation.commit_input_evidence(operation_id, commit).await
            }
            .await;
            let _ = send.send(result);
        })?;
        receive
            .await
            .context("input evidence worker ended before returning its result")?
    }

    pub(crate) fn resume_saved_control_cancellation(
        &self,
        saved: &SavedControlCancellation,
    ) -> Result<()> {
        if let Some(facts) = self.inner.control_cancellations.confirm_prepared(
            &saved.key,
            &saved.digest,
            saved.owner_epoch,
        )? {
            anyhow::ensure!(
                Arc::ptr_eq(&facts, &saved.facts),
                "Control original targets changed"
            );
        } else {
            self.inner.control_cancellations.retain_prepared(
                &saved.key,
                &saved.digest,
                saved.owner_epoch,
                saved.facts.clone(),
            )?;
            self.inner.control_cancellations.confirm_prepared(
                &saved.key,
                &saved.digest,
                saved.owner_epoch,
            )?;
        }
        saved.facts.signal();
        saved
            .facts
            .start_completion(self, &saved.key, &saved.digest, saved.owner_epoch);
        Ok(())
    }

    pub(super) async fn resume_original_control_cancellation(
        &self,
        receipt: &crate::runtime_db::control_transition::ControlReceipt,
    ) -> Result<()> {
        let mut reservations =
            mutation_owner::MutationOwner::reserve_all(vec![self.inner.mutation_owner.clone()])
                .await?;
        self.reconcile_reserved_mutations(&mut reservations).await?;
        let original_plan = self
            .inner
            .control_cancellations
            .prepared_for_receipt(&receipt.key, &receipt.command_digest)?;
        drop(reservations);
        if let Some((owner_epoch, facts)) = original_plan {
            self.resume_saved_control_cancellation(&SavedControlCancellation {
                key: receipt.key.clone(),
                digest: receipt.command_digest.clone(),
                owner_epoch,
                facts,
            })?;
        } else {
            self.reconcile_loaded_control_obligations().await?;
        }
        Ok(())
    }

    // Save the original physical targets before reconcile_all clears its ticket.
    // The caller may signal this plan only after the complete group publishes.
    pub(crate) fn control_cancellation_for_known(
        &self,
        reservation: &MutationReservation,
        known: &KnownCommit,
    ) -> Result<Option<SavedControlCancellation>> {
        reservation.validate_owner(&self.inner.mutation_owner, "control_cancellation_for_known")?;
        if let KnownCommit::State {
            runtime: Some(facts),
            ..
        } = known
        {
            if facts.owner_epoch == reservation.owner_epoch() {
                if let Some(saved) = &facts.control_cancellation {
                    return Ok(Some(saved.clone()));
                }
            }
        }
        let Some(recovery) = reservation.recovery()? else {
            return Ok(None);
        };
        let Some(witness) = recovery.witness else {
            return Ok(None);
        };
        let super::mutation_witness::MutationWitnessFamily::Control {
            key,
            command_digest,
            ..
        } = witness.family()
        else {
            return Ok(None);
        };
        let Some(facts) = witness.control_cancellation() else {
            return Ok(None);
        };
        Ok(Some(SavedControlCancellation {
            key: key.clone(),
            digest: command_digest.clone(),
            owner_epoch: witness
                .control_owner_epoch()
                .ok_or_else(|| anyhow!("Control original owner epoch missing"))?,
            facts,
        }))
    }

    pub(crate) fn spawn_owned_mutation(
        &self,
        mutation: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        self.spawn_owned_mutation_inner(mutation, false)
    }

    pub(super) fn spawn_owned_resource_refresh(
        &self,
        mutation: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        self.spawn_owned_mutation_inner(mutation, true)
    }

    fn spawn_owned_mutation_inner(
        &self,
        mutation: impl std::future::Future<Output = ()> + Send + 'static,
        resource_refresh: bool,
    ) -> Result<()> {
        let mut tasks = self
            .inner
            .mutation_tasks
            .lock()
            .expect("mutation tasks poisoned");
        if tasks.closed {
            return Err(super::execution_admission::closed_error());
        }
        tasks.handles.retain(|task| !task.is_finished());
        tasks.resource_refresh.retain(|task| !task.is_finished());
        // Registration and closing share one gate. Shutdown cannot miss a task
        // spawned immediately after taking the previous handles to drain.
        use tracing::instrument::WithSubscriber;
        let task = tokio::spawn(mutation.with_current_subscriber());
        if resource_refresh {
            tasks.resource_refresh.push(task.abort_handle());
        }
        tasks.handles.push(task);
        Ok(())
    }

    /// A closed owned-task registry does not accept more tasks. Its original
    /// Control lease remains the supervisor of an already observed terminal.
    pub(in crate::runtime) fn try_register_owned_original_child_terminal(
        &self,
        source: &Arc<super::OriginalChildTaskProducer>,
        mutation: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<bool> {
        let address = source.address();
        anyhow::ensure!(
            address.scope.agent_id == self.instance_agent_id()
                && address.scope.identity_incarnation == self.instance_incarnation()
                && address.owner_epoch == self.instance_owner_epoch(),
            "accepted child continuation crossed original instance"
        );
        let lease = source.original_lease()?;
        anyhow::ensure!(
            lease
                .original_child()?
                .as_ref()
                .is_some_and(|installed| Arc::ptr_eq(installed, source))
                && source.observed_terminal().is_some(),
            "accepted child continuation lacks its original observed lease"
        );
        let mut tasks = self
            .inner
            .mutation_tasks
            .lock()
            .expect("mutation tasks poisoned");
        if tasks.closed {
            return Ok(false);
        }
        tasks.handles.retain(|task| !task.is_finished());
        use tracing::instrument::WithSubscriber;
        tasks
            .handles
            .push(tokio::spawn(mutation.with_current_subscriber()));
        Ok(true)
    }

    pub(super) fn close_mutation_admission(&self) {
        self.inner.resources.close();
        self.inner
            .mutation_tasks
            .lock()
            .expect("mutation tasks poisoned")
            .closed = true;
    }

    pub(crate) async fn join_owned_mutations(&self) -> Result<()> {
        let joined = self.drain_original_owned_mutation_tasks().await;
        let reconciled = self.reconcile_posture_observation().await;
        joined.and(reconciled)
    }

    async fn drain_original_owned_mutation_tasks(&self) -> Result<()> {
        self.close_mutation_admission();
        let observer = self.join_resource_worker().await;
        let drain = {
            let tasks = self
                .inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned");
            tasks.drain.clone()
        };
        let mut draining = drain.lock().await;
        draining.extend(std::mem::take(
            &mut self
                .inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned")
                .handles,
        ));
        let mut failure = None;
        while let Some(task) = draining.last_mut() {
            // The supervisor retains the handle across await. Cancelling this
            // drainer leaves it for the next drainer rather than detaching it.
            let result = task.await;
            draining.pop();
            if let Err(error) = result {
                failure.get_or_insert_with(|| anyhow::Error::new(error));
            }
        }
        drop(draining);
        observer.and(failure.map_or(Ok(()), Err))
    }

    async fn reconcile_retiring_original_scope(&self) -> Result<()> {
        match self.reconcile_posture_observation().await {
            Err(error)
                if matches!(
                    error.downcast_ref::<mutation_owner::MutationOwnerError>(),
                    Some(mutation_owner::MutationOwnerError::Replaced)
                ) && !self.inner.execution_admission.is_open() =>
            {
                // Old instances still own physical resources. Only the Host's
                // current owner can resolve their original durable scope.
                let Some(bridge) = self.inner.host_bridge.as_ref() else {
                    return Err(error);
                };
                bridge
                    .reconcile_retiring_original_scope(
                        self.inner.mutation_owner.agent_id(),
                        self.inner.identity_incarnation,
                    )
                    .await
            }
            result => result,
        }
    }

    // Physical retirement preserves durable Task/Timer intent for startup
    // recovery. It stops and joins only this instance's original producers.
    pub(crate) async fn join_retiring_resources(&self) -> Result<()> {
        self.join_retiring_resources_inner(false).await.map(|_| ())
    }
    pub(crate) async fn join_retiring_resources_with_process_exit(
        &self,
    ) -> Result<Option<super::control_cancellation::RetiredProducerExit>> {
        anyhow::ensure!(
            !self.accepts_execution_admission(),
            "process exit proof requires original admission closed"
        );
        self.join_retiring_resources_inner(true).await
    }
    fn join_retiring_resources_inner(
        &self,
        observe_exit: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<Option<super::control_cancellation::RetiredProducerExit>>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            self.inner
                .control_cancellations
                .cancel_local_producers_for_retirement();
            let joined = self.drain_original_owned_mutation_tasks().await;
            let reconciled = self.reconcile_retiring_original_scope().await;
            joined.and(reconciled)?;
            // Accepted registration workers may have reached their original lease
            // after the first snapshot; local closing also fences later attachment.
            self.inner
                .control_cancellations
                .cancel_local_producers_for_retirement();
            let original_producers = if observe_exit {
                Some(
                    self.inner
                        .control_cancellations
                        .capture_retiring_producers(
                            &super::resident_input_evidence::InputEvidenceScope {
                                agent_id: self.inner.mutation_owner.agent_id().to_owned(),
                                identity_incarnation: self.inner.identity_incarnation,
                            },
                            self.inner.mutation_owner.owner_epoch(),
                        )?,
                )
            } else {
                None
            };
            self.inner
                .control_cancellations
                .drain_for_original_runtime(self, true)
                .await?;
            let mut draining = self.inner.owned_task_drain.lock().await;
            loop {
                draining.extend(std::mem::take(
                    &mut *self
                        .inner
                        .owned_task_handles
                        .lock()
                        .expect("owned tasks poisoned"),
                ));
                let Some(task) = draining.pop() else {
                    break;
                };
                // These are cancellable sleep/discovery observers. Resource-owning
                // Task/Command/Timer monitors are joined by the registry above.
                task.abort();
                let result = task.await;
                if let Err(error) = result {
                    if !error.is_cancelled() {
                        return Err(error.into());
                    }
                }
            }
            match original_producers {
                Some(snapshot) if self.inner.execution_admission.is_closed_and_quiescent() => {
                    snapshot.finish(&self.inner.control_cancellations)
                }
                Some(_) => Ok(None),
                None => Ok(None),
            }
        })
    }

    pub(crate) fn original_process_registry_id(&self) -> uuid::Uuid {
        self.inner
            .control_cancellations
            .original_process_registry_id()
    }
    pub(crate) fn original_process_registration_revision(&self) -> u64 {
        self.inner
            .control_cancellations
            .original_process_registration_revision()
    }
    pub(crate) fn original_registered_groups_quiescent(&self) -> bool {
        self.inner.execution_admission.is_closed_and_quiescent()
            && self
                .inner
                .control_cancellations
                .original_registered_groups_quiescent()
    }

    pub(crate) fn instance_owner_epoch(&self) -> u64 {
        self.inner.mutation_owner.owner_epoch()
    }

    #[inline(never)]
    pub(super) fn begin_mutation(
        &self,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RuntimeMutation>> + Send + '_>>
    {
        Box::pin(self.begin_mutation_with_owners(vec![self.inner.mutation_owner.clone()]))
    }

    #[inline(never)]
    pub(super) fn begin_mutation_until(
        &self,
        reserve_deadline: tokio::time::Instant,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RuntimeMutation>> + Send + '_>>
    {
        Box::pin(self.begin_mutation_with_owners_in(
            vec![self.inner.mutation_owner.clone()],
            None,
            None,
            PrimaryIdentityCheck::Durable,
            Some(reserve_deadline),
        ))
    }

    #[inline(never)]
    pub(super) fn begin_context_capture(
        &self,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RuntimeMutation>> + Send + '_>>
    {
        Box::pin(self.begin_mutation_with_owners_in(
            vec![self.inner.mutation_owner.clone()],
            None,
            None,
            PrimaryIdentityCheck::ContextPublication,
            None,
        ))
    }

    pub(super) async fn begin_supervised_invocation_mutation(
        &self,
        parent_task: &TaskRecord,
        child_incarnation: u64,
    ) -> Result<(
        RuntimeMutation,
        super::resident_input_evidence::InputEvidenceScope,
    )> {
        anyhow::ensure!(
            child_incarnation == self.inner.identity_incarnation
                && parent_task.agent_id != self.inner.mutation_owner.agent_id(),
            "supervised invocation differs from original child owner"
        );
        let parent = self
            .inner
            .runtime_db
            .agent_identities()
            .latest(&parent_task.agent_id)?
            .context("supervised invocation parent identity is missing")?;
        anyhow::ensure!(
            parent.status == crate::types::AgentRegistryStatus::Active
                && parent.deleted_at.is_none(),
            "supervised invocation parent identity is not active"
        );
        let parent_scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: parent.agent_id.clone(),
            identity_incarnation: parent.incarnation,
        };
        let owner = match self.inner.host_bridge.as_ref() {
            Some(bridge) => bridge.mutation_owner_for(&parent.agent_id, parent.incarnation)?,
            None => self
                .inner
                .standalone_related_mutation_owners
                .current_owner(&parent.agent_id, parent.incarnation)?,
        };
        let mutation = self
            .begin_mutation_with_owners(vec![self.inner.mutation_owner.clone(), owner])
            .await?;
        Ok((mutation, parent_scope))
    }

    #[inline(never)]
    pub(super) fn begin_message_delivery_mutation<'a>(
        &'a self,
        delivery: Option<&'a AgentMessageDeliveryRecord>,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        RuntimeMutation,
                        Option<super::resident_input_evidence::InputEvidenceScope>,
                    )>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(self.begin_message_delivery_mutation_inner(delivery))
    }

    async fn begin_message_delivery_mutation_inner(
        &self,
        delivery: Option<&AgentMessageDeliveryRecord>,
    ) -> Result<(
        RuntimeMutation,
        Option<super::resident_input_evidence::InputEvidenceScope>,
    )> {
        use rusqlite::OptionalExtension;

        let caller = delivery.and_then(|delivery| {
            let task_id = delivery.caller.current_task_id.as_deref()?;
            let owner = delivery.caller.caller_agent_id.as_deref()?;
            matches!(&delivery.caller.origin, MessageOrigin::Task { task_id: origin } if origin == task_id)
                .then_some((task_id, owner))
        });
        let Some((task_id, caller)) = caller else {
            return Ok((self.begin_mutation().await?, None));
        };
        // Discovery selects only the owner gate; the original transaction
        // qualifies the Task body and revalidates the frozen incarnation.
        let kind = self.inner.runtime_db.with_read(|connection| {
            connection
                .query_row(
                    "SELECT kind, json_extract(payload_json, '$.kind') FROM tasks
                     WHERE task_id = ?1 AND owner_agent_id = ?2",
                    rusqlite::params![task_id, caller],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(Into::into)
        })?;
        let Some((normalized, payload)) = kind else {
            return Ok((self.begin_mutation().await?, None));
        };
        anyhow::ensure!(
            normalized == payload,
            "message wait Task kind projection differs"
        );
        if normalized != "agent_message_wait" {
            return Ok((self.begin_mutation().await?, None));
        }
        let identity = self
            .inner
            .runtime_db
            .agent_identities()
            .latest(caller)?
            .context("message wait caller identity is missing")?;
        anyhow::ensure!(
            identity.status == crate::types::AgentRegistryStatus::Active
                && identity.deleted_at.is_none(),
            "message wait caller identity is not active"
        );
        let scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: identity.agent_id,
            identity_incarnation: identity.incarnation,
        };
        let owner = if scope.agent_id == self.inner.mutation_owner.agent_id() {
            anyhow::ensure!(
                scope.identity_incarnation == self.inner.identity_incarnation,
                "message wait caller differs from original target owner"
            );
            self.inner.mutation_owner.clone()
        } else {
            match self.inner.host_bridge.as_ref() {
                Some(bridge) => {
                    bridge.mutation_owner_for(&scope.agent_id, scope.identity_incarnation)?
                }
                None => self
                    .inner
                    .standalone_related_mutation_owners
                    .current_owner(&scope.agent_id, scope.identity_incarnation)?,
            }
        };
        let mutation = self
            .begin_mutation_with_owners(vec![self.inner.mutation_owner.clone(), owner])
            .await?;
        Ok((mutation, Some(scope)))
    }

    pub(super) fn validate_mutation_identity(&self) -> Result<()> {
        self.validate_mutation_identity_in(None)
    }

    fn validate_mutation_identity_in(&self, read_db: Option<&RuntimeDb>) -> Result<()> {
        let agent_id = self.inner.mutation_owner.agent_id();
        let identity = match read_db {
            Some(db) => db.agent_identities().latest(agent_id)?,
            None => self
                .inner
                .runtime_db
                .agent_identities()
                .latest_for_mutation(agent_id)?,
        };
        if let Some(identity) = identity {
            if identity.incarnation != self.inner.identity_incarnation
                || identity.status == crate::types::AgentRegistryStatus::Deleted
            {
                return Err(RuntimeMutationIdentityRetired {
                    agent_id: identity.agent_id,
                    expected_incarnation: self.inner.identity_incarnation,
                    actual_incarnation: identity.incarnation,
                    status: identity.status,
                }
                .into());
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub(super) fn begin_mutation_with_agent_deletion<'a>(
        &'a self,
        deletion: Option<&'a crate::runtime_db::repositories::AgentDeletionRequest>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RuntimeMutation>> + Send + 'a>>
    {
        Box::pin(self.begin_mutation_with_agent_deletion_inner(deletion))
    }

    async fn begin_mutation_with_agent_deletion_inner(
        &self,
        deletion: Option<&crate::runtime_db::repositories::AgentDeletionRequest>,
    ) -> Result<RuntimeMutation> {
        let Some(deletion) = deletion else {
            return self.begin_mutation().await;
        };
        let identity = self
            .inner
            .runtime_db
            .agent_identities()
            .latest(&deletion.agent_id)?;
        let Some(identity) = identity else {
            return self.begin_mutation().await;
        };
        let owner = if identity.agent_id == self.inner.mutation_owner.agent_id()
            && identity.incarnation == self.inner.identity_incarnation
        {
            self.inner.mutation_owner.clone()
        } else {
            match self.inner.host_bridge.as_ref() {
                Some(bridge) => {
                    bridge.mutation_owner_for(&identity.agent_id, identity.incarnation)?
                }
                None => self
                    .inner
                    .standalone_related_mutation_owners
                    .current_owner(&identity.agent_id, identity.incarnation)?,
            }
        };
        self.begin_mutation_with_owners(vec![self.inner.mutation_owner.clone(), owner])
            .await
    }

    async fn begin_mutation_with_owners(
        &self,
        owners: Vec<mutation_owner::MutationOwner>,
    ) -> Result<RuntimeMutation> {
        self.begin_mutation_with_owners_inner(owners, None).await
    }

    async fn begin_mutation_with_owners_inner(
        &self,
        owners: Vec<mutation_owner::MutationOwner>,
        readonly_child: Option<&crate::runtime_db::task_stop::TaskStopChildTarget>,
    ) -> Result<RuntimeMutation> {
        self.begin_mutation_with_owners_in(
            owners,
            readonly_child,
            None,
            PrimaryIdentityCheck::Durable,
            None,
        )
        .await
    }

    async fn begin_mutation_with_owners_in(
        &self,
        owners: Vec<mutation_owner::MutationOwner>,
        readonly_child: Option<&crate::runtime_db::task_stop::TaskStopChildTarget>,
        read_db: Option<&RuntimeDb>,
        identity_check: PrimaryIdentityCheck,
        reserve_deadline: Option<tokio::time::Instant>,
    ) -> Result<RuntimeMutation> {
        let measurement_started = crate::diagnostics::io_probe::start_timer();
        // reserve_all also acquires every member of a pending recovery group.
        let requested = owners.clone();
        let mut reservations = match (read_db, reserve_deadline) {
            (Some(db), _) => {
                db.wait_for_memory_lock(mutation_owner::MutationOwner::reserve_all(owners))
                    .await??
            }
            (None, Some(deadline)) => self.reserve_owners_until(owners, deadline).await?,
            (None, None) => mutation_owner::MutationOwner::reserve_all(owners).await?,
        };
        crate::diagnostics::io_probe::record_context_owner_reserved(measurement_started);
        // Original responsibility must finish on the registered worker, even
        // if the scoped caller cancels while reconciliation is in progress.
        self.reconcile_reserved_mutations(&mut reservations).await?;
        if let Some(db) = read_db {
            db.check_read_scope()?;
        }
        // Recovery can add scopes from an older operation. After atomic recovery
        // the new command owns only its explicit write set.
        reservations.retain(|reservation| {
            requested
                .iter()
                .any(|owner| reservation.matches_owner(owner))
        });
        let primary_index = reservations
            .iter()
            .position(|reservation| reservation.matches_owner(&self.inner.mutation_owner))
            .ok_or_else(|| anyhow!("runtime mutation reservation is missing"))?;
        let observation = self.inner.mutation_owner.capture()?;
        if let Some(observation) = observation.as_ref() {
            anyhow::ensure!(
                observation.state.id == self.inner.mutation_owner.agent_id(),
                "published runtime state identity mismatch"
            );
        }
        let scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: self.inner.mutation_owner.agent_id().to_owned(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        // Identity transitions publish through this reservation. Use the Ready
        // identity only after the original recovery group has been resolved.
        let published_context_identity =
            matches!(identity_check, PrimaryIdentityCheck::ContextPublication)
                && observation.as_ref().is_some_and(|root| {
                    root.token.owner_epoch == reservations[primary_index].owner_epoch()
                        && root.token.identity_incarnation == scope.identity_incarnation
                        && root.identity.as_ref().is_some_and(|identity| {
                            identity.agent_id == scope.agent_id
                                && identity.incarnation == scope.identity_incarnation
                                && identity.status == crate::types::AgentRegistryStatus::Active
                        })
                });
        match read_db {
            Some(db) => self.validate_mutation_identity_in(Some(db))?,
            None if !published_context_identity => self.validate_mutation_identity()?,
            None => {}
        }
        let mut metadata = Vec::with_capacity(reservations.len());
        let mut task_stop_readonly = Vec::new();
        for (index, reservation) in reservations.iter().enumerate() {
            if index == primary_index {
                metadata.push(None);
                continue;
            }
            if let Some(child) =
                readonly_child.filter(|child| child.scope.agent_id == reservation.agent_id())
            {
                let member = self
                    .prepare_initial_stop_readonly_member(reservation, child)
                    .await?;
                metadata.push(match member.known() {
                    KnownCommit::Metadata(facts) => Some(facts),
                    KnownCommit::State { .. } => None,
                });
                task_stop_readonly.push(member);
                continue;
            }
            let identity = self
                .inner
                .runtime_db
                .agent_identities()
                .latest(reservation.agent_id())?;
            if let Some(identity) = &identity {
                anyhow::ensure!(
                    identity.incarnation == reservation.identity_incarnation(),
                    "related mutation identity incarnation is no longer current"
                );
            }
            let state = self
                .inner
                .runtime_db
                .agent_states()
                .latest(reservation.agent_id())?;
            metadata.push(Some(Arc::new(IdentityMutationFacts {
                identity: identity.map(Arc::new),
                state: state.map(Arc::new),
            })));
        }
        let baseline = observation
            .as_ref()
            .context("loaded mutation has no committed State publication")?;
        let (candidate, base) = {
            let cache = match read_db {
                Some(db) => db.wait_for_memory_lock(self.inner.agent.lock()).await?,
                None => self.inner.agent.lock().await,
            };
            let base = RuntimeMutationBaseline::new(baseline.state.clone(), &cache);
            // The compatibility cache supplies only transient fields.
            let candidate = Box::new(RuntimeAgent {
                #[cfg(test)]
                mutation_owner: cache.mutation_owner.clone(),
                state: base.state.as_ref().clone(),
                queue: base.queue.clone(),
                current_run_abort: base.current_run_abort.clone(),
            });
            (candidate, base)
        };
        let mut mutation = RuntimeMutation {
            runtime: self.clone(),
            reservations,
            _resource_owner_wake: super::resource_refresh::ResourceOwnerWake(Arc::downgrade(
                &self.inner,
            )),
            primary_index,
            metadata,
            task_stop_readonly,
            episodes: observation.as_ref().and_then(|root| root.episodes.clone()),
            input_evidence: observation
                .as_ref()
                .and_then(|root| root.input_evidence.clone()),
            work: observation.as_ref().and_then(|root| root.work.clone()),
            tasks: observation.as_ref().and_then(|root| root.tasks.clone()),
            current: observation.as_ref().and_then(|root| root.current.clone()),
            scheduling: observation
                .as_ref()
                .and_then(|root| root.scheduling.clone()),
            queue_posture: observation.as_ref().and_then(|root| root.queue_posture),
            scheduler_events: observation.and_then(|root| root.scheduler_events),
            base,
            candidate,
            deferred_abort: None,
            control_cancellation: None,
            measurement_started,
            plan_preparation: None,
        };
        // Prepare live selectors while State is still the published root,
        // before a command can change its private candidate or freeze witnesses.
        mutation.prepare_live_current_query_in(read_db).await?;
        Ok(mutation)
    }

    async fn install_mutation_facts(&self, facts: &RuntimeMutationFacts) -> Result<()> {
        // The reservation remains held; state/cache readers can only see the
        // old publication or the complete new publication after this block.
        let scope = super::resident_input_evidence::InputEvidenceScope {
            agent_id: facts.state.id.clone(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        if let Some(current) = &facts.recovered_install {
            anyhow::ensure!(
                current.scope == scope,
                "recovered cache installation scope differs"
            );
        }
        {
            let mut agent = self.inner.agent.lock().await;
            let operator_input_changed = facts.queue.shared_messages().any(|message| {
                super::scheduler::is_operator_interjection_message(message)
                    && !agent
                        .queue
                        .shared_messages()
                        .any(|previous| previous.id == message.id)
            });
            if agent.state.active_workspace_entry != facts.state.active_workspace_entry
                || agent.state.active_skills != facts.state.active_skills
            {
                self.inner.resources.registry.invalidate(
                    super::resource_observation::ResourceInvalidation::WorkspaceChange,
                )?;
            }
            {
                let mut wait = self
                    .inner
                    .provider_cooldown_wait
                    .lock()
                    .map_err(|_| anyhow!("provider cooldown wait poisoned"))?;
                let terminal_matches =
                    facts
                        .state
                        .last_turn_terminal
                        .as_ref()
                        .is_some_and(|terminal| {
                            wait.as_ref().is_some_and(|wait| {
                                wait.turn_id.as_deref() == Some(terminal.turn_id.as_str())
                            })
                        });
                let run_ended =
                    agent.current_run_abort.is_some() && facts.current_run_abort.is_none();
                if terminal_matches
                    || run_ended
                    || facts.state.last_runtime_failure != agent.state.last_runtime_failure
                {
                    *wait = None;
                }
            }
            if operator_input_changed {
                // Fence prepared continuations at source installation, before
                // any await. Stripped notification effects cannot carry this.
                self.inner
                    .operator_interjection_revision
                    .fetch_add(1, Ordering::AcqRel);
            }
            agent.state = facts.state.as_ref().clone();
            agent.queue = facts.queue.clone();
            // An old ACK may still settle during retirement, but cannot
            // resurrect a physical run after its exact Host loop joined.
            agent.current_run_abort = if self
                .inner
                .original_loop_exit_observed
                .load(Ordering::Acquire)
            {
                None
            } else {
                facts.current_run_abort.clone()
            };
            if operator_input_changed {
                self.inner.operator_interjection_notify.notify_waiters();
            }
            if let Some(abort) = &facts.deferred_abort {
                if let Ok(mut reason) = abort.handle.reason.lock() {
                    *reason = abort.reason.clone();
                }
                abort.handle.token.cancel();
            }
        }
        #[cfg(test)]
        {
            // Preserve the original deterministic after-SQL/before-publish seam.
            let _installation = self.inner.installation_barrier.lock().await;
        }
        if let Some(bridge) = self.inner.host_bridge.as_ref() {
            for identity in facts
                .effects
                .agent_identities
                .iter()
                .filter(|identity| identity.agent_id == self.inner.mutation_owner.agent_id())
            {
                bridge
                    .install_mutation_metadata(
                        &identity.agent_id,
                        self.inner.identity_incarnation,
                        &IdentityMutationFacts {
                            identity: Some(Arc::new(identity.clone())),
                            state: Some(facts.state.clone()),
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    fn reserve_timeout_error(&self) -> mutation_owner::MutationOwnerError {
        match self.inner.mutation_owner.capture() {
            Err(error @ mutation_owner::MutationOwnerError::NeedsReconcile(_)) => error,
            Err(error @ mutation_owner::MutationOwnerError::Replaced) => error,
            _ => mutation_owner::MutationOwnerError::Busy,
        }
    }

    /// Bound only reservation acquisition by `deadline`; once acquired,
    /// reconciliation and state installation must never be cancelled mid-flight.
    pub(super) async fn reserve_owners_until(
        &self,
        owners: Vec<mutation_owner::MutationOwner>,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<mutation_owner::MutationReservation>> {
        match tokio::time::timeout_at(deadline, mutation_owner::MutationOwner::reserve_all(owners))
            .await
        {
            Ok(result) => Ok(result?),
            Err(_) => Err(self.reserve_timeout_error().into()),
        }
    }

    pub(super) async fn reconcile_posture_observation(&self) -> Result<()> {
        let mut reservations =
            mutation_owner::MutationOwner::reserve_all(vec![self.inner.mutation_owner.clone()])
                .await?;
        self.reconcile_reserved_mutations(&mut reservations).await?;
        Ok(())
    }

    pub(super) async fn reconcile_posture_observation_with_reserve_deadline(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let mut reservations = self
            .reserve_owners_until(vec![self.inner.mutation_owner.clone()], deadline)
            .await?;
        self.reconcile_reserved_mutations(&mut reservations).await?;
        Ok(())
    }

    async fn install_known_group(&self, reservations: &[MutationReservation]) -> Result<()> {
        let known = MutationReservation::validate_group_known(reservations)?;
        for (reservation, saved) in reservations.iter().zip(&known) {
            let Some(saved) = saved else {
                continue;
            };
            if let KnownCommit::Metadata(metadata) = saved {
                if let Some(bridge) = self.inner.host_bridge.as_ref() {
                    bridge
                        .install_mutation_metadata(
                            reservation.agent_id(),
                            reservation.identity_incarnation(),
                            metadata,
                        )
                        .await?;
                }
            }
            let runtime = if reservation.matches_owner(&self.inner.mutation_owner) {
                Some(self.clone())
            } else {
                match self.inner.host_bridge.as_ref() {
                    Some(bridge) => bridge.runtime_for_mutation(reservation).await?,
                    None => None,
                }
            };
            if let Some(runtime) = runtime {
                runtime.install_saved_mutation(reservation, saved).await?;
            }
        }
        Ok(())
    }

    // The slice must contain the whole pending group. No member becomes readable
    // until every saved installation has completed and all gates validate.
    pub(crate) async fn reconcile_reserved_mutations(
        &self,
        reservations: &mut [MutationReservation],
    ) -> Result<bool> {
        for reservation in reservations.iter_mut() {
            reservation.resolve_identity_rename(&self.inner.runtime_db)?;
        }
        let version = self.inner.config_snapshot.load_full();
        let task_queries = self.task_recovery_queries_for_group(reservations).await?;
        super::input_recovery::resolve_input_recovery_with_queries(
            &self.inner.runtime_db,
            reservations,
            &self.inner.input_evidence_budget,
            &version.base_context_config,
            &version.model_catalog,
            &task_queries,
        )?;
        super::control_recovery::resolve_control_recovery(
            &self.inner.runtime_db,
            reservations,
            self.current_context_config()
                .await
                .recent_episode_candidates,
            Some(self),
            &self.inner.input_evidence_budget,
        )
        .await?;
        let recent_limit = self
            .current_context_config()
            .await
            .recent_episode_candidates;
        for reservation in reservations.iter_mut() {
            let runtime = if reservation.matches_owner(&self.inner.mutation_owner) {
                Some(self.clone())
            } else {
                match self.inner.host_bridge.as_ref() {
                    Some(bridge) => bridge.runtime_for_mutation(reservation).await?,
                    None => None,
                }
            };
            super::episode_recovery::resolve_episode_recovery(
                &self.inner.runtime_db,
                std::slice::from_mut(reservation),
                recent_limit,
                runtime.as_ref(),
            )?;
        }
        let known =
            MutationReservation::validate_group_known(reservations).map_err(
                |error| match error {
                    mutation_owner::MutationOwnerError::NeedsReconcile(key) => {
                        if MutationReservation::has_recoverable_pending_recovery(reservations) {
                            anyhow::Error::new(mutation_owner::MutationOwnerError::NeedsReconcile(
                                key,
                            ))
                        } else {
                            anyhow::Error::new(StateMutationReconcileUnknownError { key })
                        }
                    }
                    other => anyhow::Error::new(other),
                },
            )?;
        if known.iter().all(Option::is_none) {
            return Ok(false);
        }
        let mut notifications = Vec::new();
        let mut cancellations = Vec::new();
        let mut restored_runtimes = Vec::new();
        for (reservation, saved) in reservations.iter().zip(&known) {
            let Some(saved) = saved else {
                continue;
            };
            if let Some(recovery) = reservation.recovery()? {
                tracing::warn!(agent_id = %recovery.key.agent_id,
                    operation_id = %recovery.key.operation_id, phase = ?recovery.phase,
                    original_outcome_known = true,
                    "restoring committed runtime mutation group without replay");
            }
            if let KnownCommit::Metadata(metadata) = saved {
                if let Some(bridge) = self.inner.host_bridge.as_ref() {
                    bridge
                        .install_mutation_metadata(
                            reservation.agent_id(),
                            reservation.identity_incarnation(),
                            metadata,
                        )
                        .await?;
                }
            }
            let runtime = if reservation.matches_owner(&self.inner.mutation_owner) {
                Some(self.clone())
            } else {
                match self.inner.host_bridge.as_ref() {
                    Some(bridge) => bridge.runtime_for_mutation(reservation).await?,
                    None => None,
                }
            };
            if let Some(runtime) = runtime {
                if let Some(plan) = runtime.control_cancellation_for_known(reservation, saved)? {
                    cancellations.push((runtime.clone(), plan));
                }
                if let Some(facts) = runtime.install_saved_mutation(reservation, saved).await? {
                    notifications.push((runtime.clone(), facts));
                }
                restored_runtimes.push(runtime);
            }
        }
        let observations = MutationReservation::reconcile_all(reservations, known)?;
        for observation in observations.into_iter().flatten() {
            trace_publication(observation.token);
        }
        // A restored receipt can lack the effects needed for selective invalidation.
        for runtime in restored_runtimes {
            runtime.reset_task_result_probes_after_reconciliation();
        }
        for (runtime, plan) in cancellations {
            runtime.resume_saved_control_cancellation(&plan)?;
        }
        for (runtime, facts) in notifications {
            runtime
                .reissue_mutation_notifications(facts.external_effects())
                .await;
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) async fn prepare_known_host_installation_fixture(
        &self,
    ) -> Result<(AgentState, CancellationToken, String)> {
        let agent_id = self.agent_state().await?.id;
        let message = self
            .enqueue(MessageEnvelope::new(
                agent_id.clone(),
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: "known Host installation fixture".into(),
                },
            ))
            .await?;
        let token = CancellationToken::new();
        {
            let mut mutation = self.begin_mutation().await?;
            mutation.state.status = AgentStatus::AwakeRunning;
            mutation.state.current_run_id = Some("host-installation-fixture".into());
            mutation.current_run_abort = Some(CurrentRunAbortHandle {
                run_id: "host-installation-fixture".into(),
                token: token.clone(),
                reason: Arc::new(StdMutex::new("fixture-active".into())),
            });
            mutation.persist_state(&self.inner.storage).await?;
        }
        let mut mutation = self.begin_mutation().await?;
        mutation.defer_abort_current_run("fixture-committed-abort");
        mutation.current_run_abort = None;
        mutation.queue.clear();
        mutation.state.pending = 0;
        mutation.state.status = AgentStatus::AwakeIdle;
        mutation.state.current_run_id = None;
        let expected_state = mutation.state.clone();
        let expected_queue = self
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)?
            .context("fixture queue entry is missing")?;
        let mut aborted_queue = expected_queue.clone();
        aborted_queue.status = QueueEntryStatus::Aborted;
        aborted_queue.updated_at = self.now();
        let event = AuditEvent::legacy("host_installation_fixture", serde_json::json!({}));
        let command = crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id,
            operation: crate::runtime_db::transitions::QueueOperation::Discard,
            mutation: crate::runtime_db::transitions::QueueMutation::Upsert(aborted_queue),
            scheduler_claim_work_item: None,
            agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(mutation.committed_state().clone())),
                record: Box::new(expected_state.clone()),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![event.clone()],
            notify_scheduler: false,
            fault: Some(TransitionFaultPoint::BeforeCacheUpdate),
            brief_evidence: Vec::new(),
        };
        let result = mutation
            .commit_transition(event.id, |scope| {
                self.inner
                    .runtime_db
                    .transitions_in_scope(scope)
                    .commit_queue(&command)
            })
            .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => bail!("fixture must leave publication pending"),
        };
        anyhow::ensure!(
            error
                .to_string()
                .contains("committed but publication requires reconciliation"),
            "fixture must reach the known publication fault: {error:#}"
        );
        let recovery = mutation.reservations[mutation.primary_index]
            .recovery()?
            .context("fixture recovery facts are missing")?;
        anyhow::ensure!(
            recovery.committed_state.as_deref() == Some(&expected_state)
                && recovery.committed_runtime.is_some(),
            "fixture must retain exact known runtime facts"
        );
        Ok((expected_state, token, message.id))
    }

    #[cfg(test)]
    pub(crate) async fn host_installation_snapshot(&self) -> (AgentState, usize, bool) {
        let agent = self.inner.agent.lock().await;
        (
            agent.state.clone(),
            agent.queue.len(),
            agent.current_run_abort.is_none(),
        )
    }

    pub fn instance_agent_id(&self) -> &str {
        self.inner.mutation_owner.agent_id()
    }

    pub(crate) fn owns_mutation_reservation(&self, reservation: &MutationReservation) -> bool {
        reservation.matches_owner(&self.inner.mutation_owner)
    }

    pub(crate) async fn install_saved_mutation(
        &self,
        reservation: &MutationReservation,
        known: &KnownCommit,
    ) -> Result<Option<Arc<RuntimeMutationFacts>>> {
        // Old-runtime handles and abort tokens do not cross an owner replacement.
        if reservation
            .validate_owner(&self.inner.mutation_owner, "install_saved_mutation")
            .is_err()
        {
            return Ok(None);
        }
        if let KnownCommit::State {
            runtime: Some(facts),
            ..
        } = known
        {
            if facts.owner_epoch == reservation.owner_epoch() {
                self.install_mutation_facts(facts).await?;
                // Notifications borrow the original ACK and retain its
                // resident/material holders until the whole group settles.
                return Ok(Some(facts.clone()));
            }
        }
        if let Some(state) = known.state() {
            let recovery = reservation.recovery()?.context("missing recovery record")?;
            anyhow::ensure!(
                recovery.known.as_ref().and_then(KnownCommit::state) == Some(state),
                "State readback differs from the original commit"
            );
            // The baseline is retained only while its publication lives; a
            // released baseline means no live publication could have diverged,
            // so the durable known facts stay authoritative.
            let original = recovery
                .original_state
                .as_ref()
                .and_then(std::sync::Weak::upgrade);
            let already_installed = recovery.installed_state_readback.as_ref() == Some(state);
            self.install_exact_durable_readback(state, original.as_deref(), already_installed)
                .await?;
            reservation.mark_state_readback_installed(&recovery.key, state)?;
        }
        Ok(None)
    }

    pub(crate) async fn reissue_mutation_notifications(
        &self,
        effects: &crate::runtime_db::transitions::PostCommitEffects,
    ) {
        // This read-only path cannot install authoritative effects or repeat SQL.
        // BeforeCacheUpdate is not a notification fault.
        self.apply_transition_notifications(effects).await;
    }

    async fn install_exact_durable_readback(
        &self,
        state: &Arc<AgentState>,
        original: Option<&AgentState>,
        already_installed: bool,
    ) -> Result<()> {
        let mut agent = self.inner.agent.lock().await;
        anyhow::ensure!(
            original.is_none_or(|original| &agent.state == original)
                || (already_installed && &agent.state == state.as_ref()),
            "runtime recovery cannot discard unpersisted state"
        );
        // An identical durable readback does not replace transient run handles.
        if &agent.state == state.as_ref() {
            return Ok(());
        }
        anyhow::ensure!(
            agent
                .current_run_abort
                .as_ref()
                .is_none_or(|handle| { state.current_run_id.as_ref() == Some(&handle.run_id) }),
            "runtime recovery conflicts with a live run handle"
        );
        agent.state = state.as_ref().clone();
        Ok(())
    }
}

fn validate_control_publication(
    delta: &crate::runtime_db::control_transition::ControlCommittedDelta,
    agent_id: &str,
) -> Result<()> {
    let effects = &delta.transition.effects;
    anyhow::ensure!(
        delta.state.id == agent_id
            && effects
                .agent_state
                .as_ref()
                .is_none_or(|change| change.record.as_ref() == &delta.state)
            && effects.tasks == delta.tasks
            && effects.timers == delta.timers
            && effects.external_triggers == delta.external_triggers
            && effects.messages == delta.result_messages
            && effects.turns == delta.turns
            && effects.execution_protocol == delta.execution_protocol,
        "Control publication differs from its canonical committed facts"
    );
    anyhow::ensure!(
        effects
            .removed_queue_message_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            == delta
                .queue_entries
                .iter()
                .map(|entry| &entry.message_id)
                .collect(),
        "Control publication omitted a canonical queue removal"
    );
    anyhow::ensure!(
        delta
            .waits
            .iter()
            .all(|wait| wait.agent_id == agent_id && wait.status == WaitConditionStatus::Cancelled)
            && delta
                .timer_wakes
                .iter()
                .all(|wake| wake.status == "cancelled"),
        "Control publication cancellation scope differs"
    );
    tracing::debug!(
        agent_id,
        waits = delta.waits.len(),
        timer_wakes = delta.timer_wakes.len(),
        "validated canonical Control cancellation facts"
    );
    Ok(())
}

fn trace_publication(token: PublicationToken) {
    tracing::trace!(
        identity_incarnation = token.identity_incarnation,
        owner_epoch = token.owner_epoch,
        publication_generation = token.generation,
        "published committed posture observation"
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "state_mutation_tests.rs"]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "state_mutation/context_preparation_tests.rs"]
mod context_preparation_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "state_mutation/dispatch_memory_auto_tests.rs"]
mod dispatch_memory_auto_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "state_mutation/bootstrap_inactive_queue_memory_tests.rs"]
mod bootstrap_inactive_queue_memory_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "state_mutation/recovery_effects_tests.rs"]
mod recovery_effects_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod plan_preparation_tests;
