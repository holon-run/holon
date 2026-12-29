use super::message_dispatch::MessageDispatchPlan;
use super::workspace_recovery::RecoveryQueueAdmission;
use super::*;
use crate::domain::execution_protocol::ExecutionBinding;
use crate::host::context_resources::ContextResourceWritersActive;
use crate::queue::provider_recovery_replay_root;
use crate::runtime_db::RuntimeStateTransitionConflict;
use crate::types::ExecutionAdmissionProvenance;
use std::ops::ControlFlow;

const QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS: u32 = 3;

/// Minted only while preparing the original Claim; never reconstructed from refs.
pub(crate) struct TaskResultReplayProjection {
    source: resident_input_evidence::EvidenceLocator,
    source_turn_id: String,
}

impl TaskResultReplayProjection {
    fn prepare(
        _runtime: &RuntimeHandle,
        source: &resident_input_evidence::QualifiedInputEvidence,
        source_turn_id: &str,
    ) -> Result<Self> {
        anyhow::ensure!(
            matches!(&source.record, resident_input_evidence::PreparedInputEvidence::Message(message)
                if message.kind == MessageKind::TaskResult),
            "TaskResult replay requires its qualified Message"
        );
        Ok(Self {
            source: source.locator.clone(),
            source_turn_id: source_turn_id.to_owned(),
        })
    }

    pub(super) fn validate(
        &self,
        source: &resident_input_evidence::QualifiedInputEvidence,
        dispatch: &MessageEnvelope,
    ) -> Result<()> {
        anyhow::ensure!(
            source.locator == self.source,
            "TaskResult replay original source changed"
        );
        let resident_input_evidence::PreparedInputEvidence::Message(canonical) = &source.record
        else {
            anyhow::bail!("TaskResult source family differs");
        };
        // The caller's parsed-source and bounded source read reserve this copy.
        let mut expected = canonical.clone();
        self.apply_to_dispatch(&mut expected);
        anyhow::ensure!(
            expected == *dispatch,
            "TaskResult dispatch differs from scheduler projection"
        );
        Ok(())
    }

    fn apply_to_dispatch(&self, dispatch: &mut MessageEnvelope) {
        dispatch
            .source_refs
            .insert("replay_source_turn_id".into(), self.source_turn_id.clone());
        dispatch.source_refs.insert(
            "replay_reason".into(),
            "interrupted_queue_claim_reentry".into(),
        );
    }
}

#[cfg(holon_lib_test_shard = "a")]
fn select_queue_message<'a>(
    queue: &'a crate::queue::RuntimeQueue,
    wait_trigger_message_ids: &std::collections::BTreeSet<String>,
) -> (Option<&'a crate::queue::QueuedInput>, bool) {
    select_queue_message_excluding(queue, wait_trigger_message_ids, &Default::default())
}

fn select_queue_message_excluding<'a>(
    queue: &'a crate::queue::RuntimeQueue,
    wait_trigger_message_ids: &std::collections::BTreeSet<String>,
    parked: &std::collections::BTreeSet<String>,
) -> (Option<&'a crate::queue::QueuedInput>, bool) {
    let head = queue.select(|entry| !parked.contains(&entry.id));
    if head.is_some_and(|item| {
        item.selection.priority == Priority::Interject || item.selection.task_rejoin
    }) {
        return (head, false);
    }
    let mut task_rejoin_barrier_reached = false;
    if let Some(entry) = queue.select(|entry| {
        if parked.contains(&entry.id) {
            return false;
        }
        if task_rejoin_barrier_reached {
            return false;
        }
        if wait_trigger_message_ids.contains(&entry.id) {
            return true;
        }
        if entry.task_rejoin {
            task_rejoin_barrier_reached = true;
        }
        false
    }) {
        return (Some(entry), true);
    }
    (head, false)
}

/// Bounded read window for finding the unsettled obligation that owns the
/// scheduler's recovery-root ordering boost.
const CHARGED_ROOT_SETTLEMENT_LIMIT: usize = 8;

pub(super) enum RunLoopPoll {
    Shutdown,
    Stopped(AgentState, usize),
    Message(ScheduledMessage),
    Idle,
    AuthorityBlocked,
    ContextPreparationInterrupted,
    ContextResourcesPending,
}

impl RunLoopPoll {
    fn outcome_name(&self) -> &'static str {
        match self {
            RunLoopPoll::Shutdown => "shutdown",
            RunLoopPoll::Stopped(_, _) => "stopped",
            RunLoopPoll::Message(_) => "message",
            RunLoopPoll::Idle => "idle",
            RunLoopPoll::AuthorityBlocked => "authority_blocked",
            RunLoopPoll::ContextPreparationInterrupted => "context_preparation_interrupted",
            RunLoopPoll::ContextResourcesPending => "context_resources_pending",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShutdownReason {
    DaemonShutdown,
}

impl ShutdownReason {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            ShutdownReason::DaemonShutdown => "daemon_shutdown",
        }
    }
}

pub(super) struct ShutdownPostureOutcome {
    pub(super) status: AgentStatus,
    pub(super) current_run_id: Option<String>,
    pub(super) aborted_run_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SleepTransitionBoundary {
    LifecycleSleep,
    RunLoopIdle,
}

impl SleepTransitionBoundary {
    fn as_str(self) -> &'static str {
        match self {
            Self::LifecycleSleep => "lifecycle_sleep",
            Self::RunLoopIdle => "run_loop_idle",
        }
    }
}

pub(super) struct SleepTransition {
    pub(super) state: AgentState,
    // False when the agent was already asleep and at most the deadline moved:
    // logical posture is unchanged, so posture/state-changed audits stay
    // quiet and only the durable agent row is refreshed.
    pub(super) posture_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BootstrapRecoveryFacts {
    pub(super) queued_messages: usize,
}

pub(super) struct ScheduledMessage {
    pub(super) message: MessageEnvelope,
    pub(super) running_state: AgentState,
    pub(super) dispatch_plan: MessageDispatchPlan,
    pub(super) scheduler_decision: scheduler::SchedulerDecision,
    // Own physical processing completion even if the scheduled value is dropped.
    pub(super) run_completion: super::control_cancellation::ControlRunCompletionGuard,
}

struct CanonicalClaimPlan {
    activation_id: String,
    scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
    work_item_id: Option<String>,
    work_item_expectation:
        Option<crate::runtime_db::transitions::SchedulerClaimWorkItemExpectation>,
    execution_protocol: crate::runtime_db::transitions::ExecutionProtocolTransition,
}

enum CanonicalClaimOutcome {
    ReduceOnly,
    ConsumeSettledRecoverySource,
    Plan(CanonicalClaimPlan),
    RejectQueued {
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
    },
    RetainQueued {
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
    },
    DeferUntilRunnable {
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
    },
    WaitForReplyOwner,
    HardBlocker(CanonicalClaimHardBlocker),
}

enum CanonicalLifecycleRecovery {
    None,
    RecoverFrom(String),
    Invalid,
}

struct CanonicalClaimHardBlocker {
    scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
    blocker_code: &'static str,
}

enum QueueHeadNoProgressCause {
    RetainedAuthority {
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
    },
    HardBlocker(CanonicalClaimHardBlocker),
    ReplanExhausted,
    InterruptedReplaySourceInvalid,
    MandatoryToolExecutionEvidenceMissing,
}

impl QueueHeadNoProgressCause {
    fn scenario_class(&self) -> Option<crate::domain::scheduler::SchedulerScenarioClass> {
        match self {
            Self::RetainedAuthority { scenario_class, .. } => Some(*scenario_class),
            Self::HardBlocker(blocker) => Some(blocker.scenario_class),
            Self::ReplanExhausted
            | Self::InterruptedReplaySourceInvalid
            | Self::MandatoryToolExecutionEvidenceMissing => None,
        }
    }

    fn reason(&self) -> &'static str {
        match self {
            Self::RetainedAuthority { reason, .. } => reason,
            Self::HardBlocker(blocker) => blocker.blocker_code,
            Self::ReplanExhausted => "canonical_claim_replan_exhausted",
            Self::InterruptedReplaySourceInvalid => "interrupted_replay_source_invalid",
            Self::MandatoryToolExecutionEvidenceMissing => {
                "mandatory_tool_execution_evidence_missing"
            }
        }
    }
}

pub(super) struct SchedulerDecisionExecutor<'a> {
    runtime: &'a RuntimeHandle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StaleRunProjectionBoundary {
    PendingSystemTick,
    RunLoopPoll,
    WakeHintSubmission,
}

impl StaleRunProjectionBoundary {
    fn as_str(self) -> &'static str {
        match self {
            Self::PendingSystemTick => "pending_system_tick",
            Self::RunLoopPoll => "run_loop_poll",
            Self::WakeHintSubmission => "wake_hint_submission",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StaleRunProjectionReconciliation {
    NoChange,
    Recovered,
}

#[derive(Clone)]
struct QueueCandidate {
    message: MessageEnvelope,
    selection: Option<crate::runtime_db::queue_source::PendingClaimSelection>,
    prior_state: AgentState,
    wait_obligation: bool,
    provider_parked: std::collections::BTreeSet<String>,
}

struct PreparedMessageSource {
    persisted_message: MessageEnvelope,
    recovery_admission: RecoveryQueueAdmission,
    plain_delivery: bool,
    isolated_legacy_execution_bindings: bool,
    interrupted_queue_entry: bool,
}

struct PreparedMessageClaim {
    candidate: QueueCandidate,
    planning_guard: super::state_mutation::RuntimeMutation,
    persisted_message: MessageEnvelope,
    isolated_legacy_execution_bindings: bool,
    canonical_claim: Option<CanonicalClaimPlan>,
    wait_transition: Option<crate::runtime_db::transitions::QueueWaitTransition>,
    task_result_replay: Option<TaskResultReplayProjection>,
    replay_source_turn_id: Option<String>,
    dispatch_plan: MessageDispatchPlan,
    effective_decision: scheduler::SchedulerDecision,
    scheduler_decision_events: [AuditEvent; 2],
}

type MessagePlanning = ControlFlow<PrepareMessageOutcome, Box<PreparedMessageClaim>>;

#[derive(Default)]
struct CanonicalClaimObservation {
    candidate: Option<scheduler::CanonicalActivationCandidate>,
    scenario: Option<scheduler::CanonicalActivationScenario>,
    work_item_revision: Option<u64>,
    work_item_scheduling_revision: Option<u64>,
    work_item_scheduling_state: Option<crate::types::WorkItemSchedulingState>,
    work_item_scheduling_reason: Option<crate::work_item_scheduling::WorkItemSchedulingReasonCode>,
    active_wait_ids: Vec<String>,
    canonical_execution: Option<crate::domain::execution_protocol::WorkItemExecutionRecord>,
}

#[derive(Default)]
pub(super) struct WaitingReplyQueue {
    pub(super) ids: std::collections::BTreeSet<String>,
    pub(super) token: Option<super::mutation_owner::PublicationToken>,
    /// Filled only by internal Inbox emission, never from message metadata.
    pub(super) inbox: Option<Box<super::inbox_wake::InboxAdmission>>,
}

impl WaitingReplyQueue {
    pub(super) fn is_current(
        &self,
        mutation: &super::state_mutation::RuntimeMutation,
    ) -> Result<bool> {
        Ok(self.token.is_none() || self.token == Some(mutation.capture_published_root()?.token))
    }

    pub(super) fn has_eligible_input(
        &self,
        mutation: &super::state_mutation::RuntimeMutation,
    ) -> bool {
        if self.ids.is_empty() {
            return !mutation.queue.is_empty();
        }
        mutation
            .queue
            .selections()
            .any(|entry| !self.ids.contains(&entry.id))
    }
}

enum PrepareMessageOutcome {
    Poll(RunLoopPoll),
    Replan,
    /// The parking event belongs to the original writer, so it travels with
    /// the outcome instead of being appended outside the qualified Audit.
    ProviderParked(Option<AuditEvent>),
    ProjectionRecoveryHeld,
    DeferredUntilRunnable,
    WaitingReply,
}

impl<'a> SchedulerDecisionExecutor<'a> {
    #[inline(never)]
    fn select_runtime_queue_message<'b>(
        &'b self,
        guard: &'b mut super::state_mutation::RuntimeMutation,
        waits: &'b std::collections::BTreeSet<String>,
        parked: &'b std::collections::BTreeSet<String>,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<(
                        Option<crate::runtime_db::queue_source::PreparedQueueClaimSource>,
                        bool,
                    )>,
                > + Send
                + 'b,
        >,
    > {
        Box::pin(self.select_runtime_queue_message_inner(guard, waits, parked))
    }

    async fn select_runtime_queue_message_inner(
        &self,
        guard: &mut super::state_mutation::RuntimeMutation,
        waits: &std::collections::BTreeSet<String>,
        parked: &std::collections::BTreeSet<String>,
    ) -> Result<(
        Option<crate::runtime_db::queue_source::PreparedQueueClaimSource>,
        bool,
    )> {
        use crate::runtime_db::queue_source::{PendingSourceRead, PreparedQueueClaimSource};

        let db = &self.runtime.inner.runtime_db;
        let scope = guard.input_evidence_scope();
        let mut stale_attempts = 0;
        let (head, wait_obligation) = loop {
            let (head, wait_obligation) =
                select_queue_message_excluding(&guard.queue, waits, parked);
            let Some(head) = head else {
                return Ok((None, wait_obligation));
            };
            use crate::runtime_db::{persistence_certainty, PersistenceCertainty};

            let mut id = head.selection.id.clone();
            let (mut read, scheduling_invalidated) = db
                .qualify_selected_pending_source_with_scheduling_status(
                    &scope,
                    &self.runtime.inner.input_evidence_budget,
                    &id,
                    self.runtime.now(),
                )?;
            if scheduling_invalidated {
                guard
                    .reload_owner_scheduling_request(
                        &super::resident_scheduling::SchedulingCaptureRequest::current(),
                    )
                    .await?;
            }
            if let PendingSourceRead::Verified(source) = read {
                if let Some(recovery_id) = self.attached_recovery_candidate(
                    &guard.queue,
                    parked,
                    &source.message,
                    wait_obligation,
                )? {
                    if recovery_id == id {
                        let precedes =
                            self.attached_recovery_precedes(&source.message, &source.message)?;
                        return Ok((Some(source), precedes));
                    }
                    read = db.selected_pending_source(&scope, &recovery_id)?;
                    if let PendingSourceRead::Verified(replay) = read {
                        if self.attached_recovery_precedes(&source.message, &replay.message)? {
                            return Ok((Some(replay), true));
                        }
                        return Ok((Some(source), wait_obligation));
                    }
                    id = recovery_id;
                } else {
                    break (source, wait_obligation);
                }
            }
            match read {
                PendingSourceRead::Verified(..) => unreachable!("verified input resolved above"),
                PendingSourceRead::NotPending => {
                    if guard.reconcile_unclaimable_queue_source(&id).await? {
                        stale_attempts = 0;
                        continue;
                    }
                }
                PendingSourceRead::Rejected(reason, version) => {
                    let result = db.quarantine_rejected_pending_source(
                        &scope,
                        &id,
                        &version,
                        reason,
                        self.runtime.now(),
                    );
                    let committed = match result {
                        Ok(changed) => changed,
                        Err(error)
                            if persistence_certainty(&error)
                                == Some(PersistenceCertainty::Indeterminate) =>
                        {
                            if !db
                                .rejected_pending_source_quarantine_committed(&scope, &id, reason)?
                            {
                                return Err(error);
                            }
                            true
                        }
                        Err(error) => return Err(error),
                    };
                    if committed {
                        anyhow::ensure!(
                            guard.reconcile_unclaimable_queue_source(&id).await?,
                            "committed queue quarantine is not terminal"
                        );
                        stale_attempts = 0;
                        continue;
                    }
                }
            }
            stale_attempts += 1;
            anyhow::ensure!(
                stale_attempts < super::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS,
                "selected queue entry changed during source proof"
            );
        };
        let has_provider_recovery = !wait_obligation
            && head.message.priority != Priority::Interject
            && !crate::wake_contract::has_operator_queue_authority(&head.message)
            && super::turn::TurnModelSelection::message_has_provider_recovery_provenance(
                &head.message,
            );
        if !has_provider_recovery {
            return Ok((Some(head), wait_obligation));
        }
        if let Some(id) = Self::recovery_scanner_candidate(&guard.queue, parked, &head.message) {
            let id = id.to_owned();
            if let PendingSourceRead::Verified(source) = db.selected_pending_source(&scope, &id)? {
                if Self::is_recovery_scanner_for(&source.message, &head.message) {
                    let recovery = guard
                        .prepare_scheduler_read(
                            Some(&source.message),
                            Default::default(),
                            std::collections::BTreeSet::from([id]),
                            self.runtime.now(),
                        )
                        .await?;
                    if super::task_reads::task_result_recovery_deliverable(
                        &source.message,
                        &recovery.tasks,
                        &recovery.work,
                        &recovery.recovered_replies,
                    )? {
                        return Ok((Some(source), true));
                    }
                }
            }
        }
        if let Some(root) = self.charged_recovery_root_message_id(&head.message) {
            if let Some(id) =
                Self::charged_recovery_candidate(&guard.queue, parked, &head.message, &root)
            {
                if let PendingSourceRead::Verified(replay) =
                    db.selected_pending_source(&scope, id)?
                {
                    if Self::is_charged_recovery_for(&replay.message, &head.message, &root) {
                        return Ok((Some(replay), true));
                    }
                }
            }
        }
        Ok((Some(head), wait_obligation))
    }

    #[cfg(holon_lib_test_shard = "a")]
    fn select_runtime_queue_message_from_queue<'q>(
        &self,
        queue: &'q crate::queue::RuntimeQueue,
        waits: &std::collections::BTreeSet<String>,
        parked: &std::collections::BTreeSet<String>,
        recovery: Option<&super::state_mutation::PreparedSchedulerRead>,
    ) -> Result<(Option<&'q MessageEnvelope>, bool)> {
        let (selected, wait_obligation) = if parked.is_empty() {
            select_queue_message(queue, waits)
        } else {
            select_queue_message_excluding(queue, waits, parked)
        };
        let selected = (
            selected
                .map(|entry| {
                    entry
                        .envelope()
                        .context("selected queue entry needs a canonical source read")
                })
                .transpose()?,
            wait_obligation,
        );
        let Some(head) = selected.0 else {
            return Ok(selected);
        };
        if let Some(id) = self.attached_recovery_candidate(queue, parked, head, wait_obligation)? {
            if let Some(replay) = queue.peek_next_matching(|message| message.id == id) {
                if self.attached_recovery_precedes(head, replay)? {
                    return Ok((Some(replay), true));
                }
            }
            return Ok(selected);
        }
        if !wait_obligation
            && head.priority != Priority::Interject
            && !crate::wake_contract::has_operator_queue_authority(head)
            && super::turn::TurnModelSelection::message_has_provider_recovery_provenance(head)
        {
            if let Some(id) = Self::recovery_scanner_candidate(queue, parked, head) {
                if let Some(source) = queue.peek_next_matching(|message| message.id == id) {
                    let read =
                        recovery.context("queue recovery selection omitted qualified Task/Work")?;
                    if Self::is_recovery_scanner_for(source, head)
                        && super::task_reads::task_result_recovery_deliverable(
                            source,
                            &read.tasks,
                            &read.work,
                            &read.recovered_replies,
                        )?
                    {
                        return Ok((Some(source), true));
                    }
                }
            }
            if let Some(root) = self.charged_recovery_root_message_id(head) {
                if let Some(id) = Self::charged_recovery_candidate(queue, parked, head, &root) {
                    if let Some(replay) = queue.peek_next_matching(|message| message.id == id) {
                        if Self::is_charged_recovery_for(replay, head, &root) {
                            return Ok((Some(replay), true));
                        }
                    }
                }
            }
        }
        Ok(selected)
    }

    fn attached_recovery_candidate(
        &self,
        queue: &crate::queue::RuntimeQueue,
        parked: &std::collections::BTreeSet<String>,
        head: &MessageEnvelope,
        wait_obligation: bool,
    ) -> Result<Option<String>> {
        if wait_obligation
            || head.priority == Priority::Interject
            || crate::wake_contract::has_operator_queue_authority(head)
        {
            return Ok(None);
        }
        if !crate::wake_contract::is_agent_message(head)
            && !super::turn::TurnModelSelection::message_has_provider_recovery_provenance(head)
            && self
                .runtime
                .inner
                .runtime_db
                .task_result_settlements()
                .interrupted_admitted_result_anchor(&head.agent_id, &head.id, self.runtime.now())?
                .is_none()
        {
            return Ok(None);
        }
        // A recovered, already attached snapshot precedes fresh ordinary input.
        Ok(self
            .runtime
            .idle_batch_recovery_message(queue)?
            .filter(|id| !parked.contains(id)))
    }

    fn attached_recovery_precedes(
        &self,
        head: &MessageEnvelope,
        replay: &MessageEnvelope,
    ) -> Result<bool> {
        if !super::turn::TurnModelSelection::message_has_provider_recovery_provenance(head) {
            return Ok(true);
        }
        let result_id = replay
            .source_refs
            .get("task_result_message_id")
            .unwrap_or(&replay.id);
        Ok(head.work_item_id == replay.work_item_id
            && self
                .runtime
                .inner
                .runtime_db
                .task_result_settlements()
                .interrupted_admitted_result_anchor(
                    &replay.agent_id,
                    result_id,
                    self.runtime.now(),
                )?
                .as_deref()
                == Some(replay.id.as_str()))
    }

    fn recovery_scanner_candidate<'q>(
        queue: &'q crate::queue::RuntimeQueue,
        parked: &std::collections::BTreeSet<String>,
        retry: &MessageEnvelope,
    ) -> Option<&'q str> {
        queue
            .selections()
            .take_while(|entry| entry.priority != Priority::Interject && !entry.operator_barrier)
            .find(|entry| {
                entry.result_scanner
                    && entry.recovery_owner == retry.work_item_id
                    && !parked.contains(&entry.id)
            })
            .map(|entry| entry.id.as_str())
    }

    fn charged_recovery_candidate<'q>(
        queue: &'q crate::queue::RuntimeQueue,
        parked: &std::collections::BTreeSet<String>,
        retry: &MessageEnvelope,
        root: &str,
    ) -> Option<&'q str> {
        queue
            .selections()
            .take_while(|entry| entry.priority != Priority::Interject && !entry.operator_label)
            .find(|entry| {
                entry.lineage_root.as_deref() == Some(root)
                    && entry.recovery_owner == retry.work_item_id
                    && !parked.contains(&entry.id)
            })
            .map(|entry| entry.id.as_str())
    }

    fn is_recovery_scanner_for(source: &MessageEnvelope, retry: &MessageEnvelope) -> bool {
        source.priority != Priority::Interject
            && !crate::wake_contract::has_operator_queue_authority(source)
            && source.agent_id == retry.agent_id
            && source.work_item_id == retry.work_item_id
            && scheduler::runtime_owned_internal_followup(source)
            && matches!(&source.origin, MessageOrigin::System { subsystem }
                if subsystem == "task_result_recovery")
    }

    fn is_charged_recovery_for(
        replay: &MessageEnvelope,
        retry: &MessageEnvelope,
        root: &str,
    ) -> bool {
        replay.priority != Priority::Interject
            && replay.authority_class != AuthorityClass::OperatorInstruction
            && replay.agent_id == retry.agent_id
            && replay.work_item_id == retry.work_item_id
            && scheduler::runtime_owned_internal_followup(replay)
            && matches!(&replay.origin, MessageOrigin::System { subsystem }
                if subsystem == "model_lineage_recovery")
            && provider_recovery_replay_root(replay) == Some(root)
    }

    /// Message id of the settlement's latest charged recovery root, if that
    /// obligation is still unsettled for the selected lineage's owner.
    fn charged_recovery_root_message_id(&self, retry: &MessageEnvelope) -> Option<String> {
        let records = self
            .runtime
            .inner
            .runtime_db
            .task_result_settlements()
            .unsettled_for_agent(&retry.agent_id, CHARGED_ROOT_SETTLEMENT_LIMIT)
            .ok()?;
        records
            .iter()
            .find(|record| record.work_item_id == retry.work_item_id)
            .and_then(|record| record.last_recovery_root_attempt_id.as_deref())
            .and_then(|attempt_id| attempt_id.strip_prefix("activation:message:"))
            .map(str::to_owned)
    }

    async fn queue_candidate_is_selected(
        &self,
        guard: &mut super::state_mutation::RuntimeMutation,
        candidate: &QueueCandidate,
    ) -> Result<bool> {
        let request = super::work_reads::live_work_request();
        guard.prepare_owner_work_request(&request).await?;
        let work = guard.capture_work(&request)?;
        let waits = work
            .unresolved_wait_conditions()?
            .into_iter()
            .filter(|wait| wait.status == crate::types::WaitConditionStatus::Triggered)
            .filter_map(|wait| wait.trigger_message_id.clone())
            .collect();
        let (selected, obligation) = self
            .select_runtime_queue_message(guard, &waits, &candidate.provider_parked)
            .await?;
        Ok(
            selected.is_some_and(|source| source.message.id == candidate.message.id)
                && obligation == candidate.wait_obligation,
        )
    }

    pub(super) fn new(runtime: &'a RuntimeHandle) -> Self {
        Self { runtime }
    }

    /// Observability hook for the run-loop idle poll: a queue head stuck in
    /// queued/interrupted without dequeue progress stays unclaimed; the
    /// advisory scopes itself to that entry (#3607, #5858). Rate limiting
    /// happens in the advisory itself.
    pub(super) fn pending_queue_head_starved_advisory_if_due(
        &self,
        entry: &super::input_consumption::read::QualifiedQueueRead,
        queue_len: usize,
    ) -> Result<Option<AuditEvent>> {
        let status = match entry.status {
            QueueEntryStatus::Queued => "queued",
            QueueEntryStatus::Interrupted => "interrupted",
            _ => return Ok(None),
        };
        let waiting_ms = (self.runtime.now() - entry.updated_at)
            .num_milliseconds()
            .max(0);
        if waiting_ms < scheduler::QUEUE_HEAD_STARVATION_AFTER_MS {
            return Ok(None);
        }
        scheduler::pending_queue_head_starved_advisory(
            &self.runtime.inner.storage,
            &entry.agent_id,
            &entry.message_id,
            status,
            waiting_ms,
            queue_len,
            self.runtime.now(),
        )
    }

    /// Validate the active workspace projection before claiming queued work.
    /// Transactional fallback changes the projection, not queue admission.
    /// After planning, retry instead of using a plan made for the old root.
    #[inline(never)]
    fn reconcile_projection_recovery_gate<'b>(
        &'b self,
        guard: &'b mut super::state_mutation::RuntimeMutation,
        planned: bool,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<RunLoopPoll>>> + Send + 'b>,
    > {
        Box::pin(self.reconcile_projection_recovery_gate_inner(guard, planned))
    }

    async fn reconcile_projection_recovery_gate_inner(
        &self,
        guard: &mut super::state_mutation::RuntimeMutation,
        planned: bool,
    ) -> Result<Option<RunLoopPoll>> {
        let state = guard.committed_state();
        if matches!(state.status, AgentStatus::Stopped)
            || self.runtime.inner.shutdown_requested.load(Ordering::SeqCst)
        {
            return Ok(None);
        }
        let decision =
            super::workspace_recovery::claim_projection_gate(self.runtime, state).await?;
        match decision {
            super::workspace_recovery::ProjectionGateDecision::Proceed => {
                if guard.state.projection_dispatch_block.take().is_some() {
                    guard.persist_state(&self.runtime.inner.storage).await?;
                    if planned {
                        return Ok(Some(RunLoopPoll::Idle));
                    }
                }
                Ok(None)
            }
            super::workspace_recovery::ProjectionGateDecision::Blocked { reason, detail } => {
                tracing::warn!(
                    agent_id = %state.id,
                    reason = %reason,
                    detail = %detail,
                    "projection gate blocked dispatch before claim"
                );
                if reason != "projection_recovery_pause" {
                    self.record_projection_dispatch_block(guard, reason).await?;
                }
                Ok(Some(RunLoopPoll::AuthorityBlocked))
            }
            super::workspace_recovery::ProjectionGateDecision::Recover(evidence) => {
                let state = state.clone();
                let agent_id = state.id.clone();
                let result = super::workspace_recovery::recover_to_agent_home(
                    self.runtime,
                    guard,
                    &state,
                    &evidence,
                )
                .await;
                match result {
                    Ok(()) => {
                        tracing::info!(agent_id = %agent_id,
                            "agent recovered to AgentHome after confirmed projection loss");
                        Ok(planned.then_some(RunLoopPoll::Idle))
                    }
                    Err(error) => {
                        tracing::warn!(agent_id = %agent_id, error = %error,
                            "projection recovery commit failed; state retained for retry");
                        Ok(Some(RunLoopPoll::AuthorityBlocked))
                    }
                }
            }
        }
    }

    async fn record_projection_dispatch_block(
        &self,
        guard: &mut super::state_mutation::RuntimeMutation,
        reason: &str,
    ) -> Result<()> {
        let Some(entry) = guard.state.active_workspace_entry.as_ref() else {
            return Ok(());
        };
        let previous = guard
            .state
            .projection_dispatch_block
            .as_ref()
            .filter(|block| block.execution_root_id == entry.execution_root_id);
        if previous.is_some_and(|block| block.reason == reason) {
            return Ok(());
        }
        let release_condition = match reason {
            "in_flight_business" => "wait for live execution, tasks, and claims to settle",
            "live_task_result_admission" => {
                "wait for the result activation and parent turn to finish; if idle, reconcile missing or conflicting terminal evidence at startup"
            }
            "projection_claim_evidence_conflict" => {
                "reconcile the current claim and settlement evidence"
            }
            "projection_agent_home_unavailable" => "restore access to this agent's AgentHome",
            "projection_cwd_unreadable" => "restore a readable cwd within the worktree",
            "projection_path_unreadable" | "projection_path_not_directory" => {
                "restore a readable worktree directory or confirm the root is absent"
            }
            _ => "restore a consistent active worktree registration and filesystem evidence",
        };
        guard.state.projection_dispatch_block =
            Some(Box::new(crate::types::ProjectionDispatchBlock {
                execution_root_id: entry.execution_root_id.clone(),
                reason: reason.into(),
                first_observed_at: previous
                    .map_or_else(|| self.runtime.now(), |block| block.first_observed_at),
                release_condition: release_condition.into(),
            }));
        guard.persist_state(&self.runtime.inner.storage).await
    }

    pub(super) fn unsettled_turn_id(state: &AgentState) -> Option<&str> {
        // Older idle projections can retain the last settled Turn ID.
        state.current_turn_id.as_deref().filter(|id| {
            !state
                .last_turn_terminal
                .as_ref()
                .is_some_and(|terminal| terminal.turn_id == *id)
        })
    }

    pub(super) async fn reconcile_stale_run_projection(
        &self,
        boundary: StaleRunProjectionBoundary,
    ) -> Result<StaleRunProjectionReconciliation> {
        let needs_reconciliation = self
            .runtime
            .read_resident_agent(|guard| {
                guard.state.status != AgentStatus::Stopped
                    && (guard.state.status == AgentStatus::AwakeRunning
                        || guard.state.current_run_id.is_some()
                        || Self::unsettled_turn_id(&guard.state).is_some())
                    && !guard
                        .state
                        .current_run_id
                        .as_ref()
                        .zip(guard.current_run_abort.as_ref())
                        .is_some_and(|(run_id, handle)| run_id == &handle.run_id)
            })
            .await?;
        if !needs_reconciliation {
            return Ok(StaleRunProjectionReconciliation::NoChange);
        }

        let runtime = self.runtime.clone();
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        self.runtime.spawn_owned_mutation(async move {
            let result = SchedulerDecisionExecutor::new(&runtime)
                .reconcile_stale_run_projection_inner(boundary)
                .await;
            let _ = result_tx.send(result);
        })?;
        result_rx
            .await
            .map_err(|_| anyhow!("stale run projection reconciliation worker stopped"))?
    }

    async fn reconcile_stale_run_projection_inner(
        &self,
        boundary: StaleRunProjectionBoundary,
    ) -> Result<StaleRunProjectionReconciliation> {
        let mut guard = self.runtime.begin_mutation().await?;
        if guard.state.status == AgentStatus::Stopped {
            return Ok(StaleRunProjectionReconciliation::NoChange);
        }

        let projected_run_id = guard.state.current_run_id.clone();
        let handle = guard.current_run_abort.as_ref().cloned();
        // A missing cancellation handle does not prove that the foreground
        // writer exited. Preserve the dispatch, even if already projected idle.
        if handle.is_none() {
            if let Some(turn_id) = Self::unsettled_turn_id(&guard.state).map(str::to_owned) {
                if let Some(pending) = self
                    .runtime
                    .storage()
                    .read_tool_executions_for_turn(&turn_id)?
                    .into_iter()
                    .find(|tool| {
                        tool.status == crate::types::ToolExecutionStatus::Pending
                            && crate::tool::names::EXTERNAL_COMMAND_TOOLS
                                .contains(&tool.tool_name.as_str())
                    })
                {
                    let recovery = "Verify executor quiescence, then use startup recovery; do not rerun the command";
                    let event = AuditEvent::legacy(
                        "foreground_command_ownership_unknown",
                        serde_json::json!({
                            "agent_id": guard.state.id,
                            "turn_id": turn_id,
                            "run_id": projected_run_id,
                            "binding": guard.state.current_execution_binding,
                            "tool_execution_id": pending.id,
                            "call_binding": pending.call_binding,
                            "boundary": boundary.as_str(),
                            "recovery": recovery,
                        }),
                    );
                    guard.append_original_audit_event(event).await?;
                    bail!(
                        "foreground_command_ownership_unknown: turn={turn_id} tool={}; {recovery}",
                        pending.id
                    );
                }
            }
        }
        if guard.state.status != AgentStatus::AwakeRunning && projected_run_id.is_none() {
            return Ok(StaleRunProjectionReconciliation::NoChange);
        }
        match (projected_run_id.as_deref(), handle.as_ref()) {
            (Some(projected_run_id), Some(handle)) if handle.run_id == projected_run_id => {
                return Ok(StaleRunProjectionReconciliation::NoChange);
            }
            (Some(projected_run_id), Some(handle)) if handle.run_id != projected_run_id => {
                let event = AuditEvent::legacy(
                    "scheduler_run_projection_invariant_violation",
                    serde_json::json!({
                        "agent_id": guard.state.id,
                        "boundary": boundary.as_str(),
                        "status": guard.state.status,
                        "projected_run_id": projected_run_id,
                        "handle_run_id": handle.run_id,
                        "handle_cancelled": handle.token.is_cancelled(),
                    }),
                );
                guard.append_original_audit_event(event).await?;
                bail!(
                    "scheduler run projection mismatch for agent {} at {}: projected run {} but runtime owns {}",
                    guard.state.id,
                    boundary.as_str(),
                    projected_run_id,
                    handle.run_id
                );
            }
            (None, Some(handle)) => {
                let event = AuditEvent::legacy(
                    "scheduler_run_projection_invariant_violation",
                    serde_json::json!({
                        "agent_id": guard.state.id,
                        "boundary": boundary.as_str(),
                        "status": guard.state.status,
                        "projected_run_id": Value::Null,
                        "handle_run_id": handle.run_id,
                        "handle_cancelled": handle.token.is_cancelled(),
                    }),
                );
                guard.append_original_audit_event(event).await?;
                bail!(
                    "scheduler run projection mismatch for agent {} at {}: runtime owns {} without a projected run id",
                    guard.state.id,
                    boundary.as_str(),
                    handle.run_id
                );
            }
            _ => {}
        }

        let previous_state = guard.state.clone();
        let mut recovered_state = previous_state.clone();
        scheduler::apply_idle_projection(&mut recovered_state, &self.runtime.inner.storage)?;
        let event = AuditEvent::legacy(
            "scheduler_stale_run_projection_recovered",
            serde_json::json!({
                "agent_id": recovered_state.id,
                "boundary": boundary.as_str(),
                "previous_status": previous_state.status,
                "previous_run_id": previous_state.current_run_id,
                "next_status": recovered_state.status,
                "queue_len": guard.queue.len(),
                "pending_wake_hint": recovered_state.has_pending_wake(),
                "handle_disposition": "missing",
            }),
        );
        let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
            agent_id: recovered_state.id.clone(),
            expected_incarnation: Some(self.runtime.inner.identity_incarnation),
            agent_state: crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(guard.committed_state().clone())),
                record: Box::new(recovered_state.clone()),
            },
            audit_events: vec![event],
            fault: self.runtime.take_transition_fault(),
        };
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::plain_posture(
            guard.input_evidence_scope(),
            command.audit_events[0].id.clone(),
            Utc::now(),
            command,
        )?;
        let commit = guard.commit_prepared_input_transition(prepared).await?;
        drop(guard);
        self.runtime.apply_transition_commit(commit).await;
        Ok(StaleRunProjectionReconciliation::Recovered)
    }

    #[cfg(test)]
    pub(super) async fn apply_control(&self, requested_action: ControlAction) -> Result<()> {
        let action = requested_action.canonical();
        let mut guard = self.runtime.begin_mutation().await?;
        let previous_status = guard.state.status.clone();
        let previous_run_id = guard.state.current_run_id.clone();
        let previous_sleeping_until = guard.state.sleeping_until;
        let previous_pending_wake_hint = guard.state.has_pending_wake();
        let mut aborted_run_id = None;

        match action {
            ControlAction::Start => {
                scheduler::apply_start_projection(&mut guard.state);
                scheduler::apply_idle_projection(&mut guard.state, &self.runtime.inner.storage)?;
            }
            ControlAction::Stop => {
                if let Some(handle) = guard.current_run_abort.as_ref() {
                    aborted_run_id = Some(handle.run_id.clone());
                }
                guard.defer_abort_current_run("agent_stopped");
                scheduler::apply_stop_projection(&mut guard.state);
            }
        }

        self.runtime
            .inner
            .storage
            .append_event(&Self::posture_decision(
                "lifecycle_control",
                match action {
                    ControlAction::Start => "start",
                    ControlAction::Stop => "stop",
                },
                &previous_status,
                &guard.state.status,
                vec![
                    format!("requested_action={requested_action:?}"),
                    format!("canonical_action={action:?}"),
                    format!("previous_run_id={previous_run_id:?}"),
                    format!("next_run_id={:?}", guard.state.current_run_id),
                    format!("previous_sleeping_until={previous_sleeping_until:?}"),
                    format!("next_sleeping_until={:?}", guard.state.sleeping_until),
                    format!("previous_pending_wake_hint={previous_pending_wake_hint}"),
                    format!("next_pending_wake_hint={}", guard.state.has_pending_wake()),
                    format!("aborted_run_id={aborted_run_id:?}"),
                ],
            ))?;
        if &guard.state == guard.committed_state() {
            guard.install_transient().await?;
        } else {
            guard.persist_state(&self.runtime.inner.storage).await?;
        }

        Ok(())
    }

    pub(super) async fn request_shutdown(
        &self,
        reason: ShutdownReason,
    ) -> Result<ShutdownPostureOutcome> {
        let mut guard = self.runtime.begin_mutation().await?;
        let mut aborted_run_id = None;
        let mut should_write = false;

        if let Some(handle) = guard.current_run_abort.as_ref() {
            aborted_run_id = Some(handle.run_id.clone());
            guard.defer_abort_current_run(reason.as_str());
            if matches!(guard.state.status, AgentStatus::AwakeRunning) {
                scheduler::apply_idle_status_projection(
                    &mut guard.state,
                    &self.runtime.inner.storage,
                )?;
            }
            guard.state.current_run_id = None;
            should_write = true;
        } else if guard.state.current_run_id.is_some() {
            guard.state.current_run_id = None;
            should_write = true;
        }

        if should_write {
            if &guard.state == guard.committed_state() {
                guard.install_transient().await?;
            } else {
                guard.persist_state(&self.runtime.inner.storage).await?;
            }
        }

        Ok(ShutdownPostureOutcome {
            status: guard.state.status.clone(),
            current_run_id: guard.state.current_run_id.clone(),
            aborted_run_id,
        })
    }

    #[cfg(test)]
    pub(super) async fn bootstrap_recovered(&self) -> Result<AgentState> {
        let deadline =
            tokio::time::Instant::now() + self.runtime.bootstrap_reconcile_wait_timeout();
        self.bootstrap_recovered_until(deadline).await
    }

    pub(super) async fn bootstrap_recovered_until(
        &self,
        reconcile_deadline: tokio::time::Instant,
    ) -> Result<AgentState> {
        loop {
            // A past deadline is not a receipt. Resolve historical evidence outside
            // mutation ownership and discard it if the publication changed.
            // Wait out any concurrent commit or pending prior reconciliation instead
            // of failing bootstrap on a retryable `NeedsReconcile` window.
            let consumed = match self
                .runtime
                .capture_published_root_reconciling_until(reconcile_deadline)
                .await?
            {
                Some(root) if self.completed_sleep_wake(&root.state)? => Some(root.token),
                _ => None,
            };
            let mut guard = match self.runtime.begin_mutation_until(reconcile_deadline).await {
                Ok(guard) => guard,
                Err(error)
                    if RuntimeHandle::is_retryable_needs_reconcile(&error)
                        && self.runtime.accepts_execution_admission()
                        && tokio::time::Instant::now() < reconcile_deadline =>
                {
                    let remaining =
                        reconcile_deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::time::sleep(
                        remaining.min(RuntimeHandle::BOOTSTRAP_RECONCILE_POLL_INTERVAL),
                    )
                    .await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let facts = BootstrapRecoveryFacts {
                queued_messages: guard.queue.len(),
            };
            let clear_sleep = consumed.is_some()
                && facts.queued_messages == 0
                && consumed == Some(guard.capture_published_root()?.token);
            if clear_sleep {
                guard.state.sleeping_until = None;
            }
            if apply_bootstrap_recovered_projection(&mut guard.state, facts) || clear_sleep {
                guard.persist_state(&self.runtime.inner.storage).await?;
            }
            return Ok(guard.state.clone());
        }
    }

    fn completed_sleep_wake(&self, state: &AgentState) -> Result<bool> {
        use crate::types::{TurnTerminalSummary, TurnTriggerSummary};

        let (Some(deadline), Some(terminal)) = (state.sleeping_until, &state.last_turn_terminal)
        else {
            return Ok(false);
        };
        if state.status != AgentStatus::Asleep
            || state.pending != 0
            || state.has_pending_wake()
            || state.current_run_id.is_some()
            || state
                .current_turn_id
                .as_ref()
                .is_some_and(|id| id != &terminal.turn_id)
            || terminal.kind != TurnTerminalKind::Completed
            || terminal.turn_index != state.turn_index
            || terminal.completed_at < deadline
            || terminal.completed_at > self.runtime.now()
        {
            return Ok(false);
        }
        let db = &self.runtime.inner.runtime_db;
        let Some(turn) = db
            .turn_records()
            .by_id(Some(&state.id), &terminal.turn_id)?
        else {
            return Ok(false);
        };
        let Some(trigger) = turn.trigger else {
            return Ok(false);
        };
        let Some(id) = &trigger.message_id else {
            return Ok(false);
        };
        if turn.agent_id != state.id
            || turn.turn_id != terminal.turn_id
            || turn.turn_index != terminal.turn_index
            || turn.terminal != Some(TurnTerminalSummary::from_terminal(terminal))
            || turn.created_at > terminal.completed_at
            || !turn.input_message_ids.contains(id)
            || state
                .current_execution_binding
                .as_ref()
                .is_some_and(|binding| {
                    binding.turn_id != turn.turn_id || &binding.source_message_id != id
                })
            || trigger.kind != MessageKind::SystemTick
            || trigger.authority_class != AuthorityClass::RuntimeInstruction
            || !matches!(&trigger.origin, MessageOrigin::System { subsystem } if subsystem == "sleep_duration")
        {
            return Ok(false);
        }
        let Some(tick) = db.messages().by_id(Some(&state.id), id)? else {
            return Ok(false);
        };
        Ok(tick.agent_id == state.id
            && tick.created_at >= deadline
            && tick.created_at <= turn.created_at
            && tick.delivery_surface == Some(MessageDeliverySurface::RuntimeSystem)
            && tick.admission_context == Some(AdmissionContext::RuntimeOwned)
            && TurnTriggerSummary::from_message(&tick) == trigger
            && tick
                .metadata
                .as_ref()
                .and_then(|value| value.pointer("/sleep_wait/sleeping_until"))
                == Some(&serde_json::json!(deadline)))
    }

    pub(super) async fn transition_to_sleep(
        &self,
        sleeping_until: Option<chrono::DateTime<chrono::Utc>>,
        boundary: SleepTransitionBoundary,
    ) -> Result<Option<SleepTransition>> {
        let mut guard = self.runtime.begin_mutation().await?;
        if matches!(guard.state.status, AgentStatus::Stopped) {
            return Ok(None);
        }
        let previous_status = guard.state.status.clone();
        let previous_run_id = guard.state.current_run_id.clone();
        let previous_sleeping_until = guard.state.sleeping_until;
        // A sleep decision is posture, not physical completion of the current
        // dispatch. Its original queue settlement releases the run identity.
        let dispatch_run = guard.state.current_run_id.clone().filter(|run_id| {
            guard.state.status != AgentStatus::Stopped
                && guard
                    .current_run_abort
                    .as_ref()
                    .is_some_and(|handle| &handle.run_id == run_id)
                && guard
                    .state
                    .current_execution_binding
                    .as_ref()
                    .is_some_and(|binding| {
                        guard.state.current_turn_id.as_deref() == Some(binding.turn_id.as_str())
                    })
        });
        let posture_changed = previous_status != AgentStatus::Asleep;
        if posture_changed {
            let event = Self::posture_decision(
                boundary.as_str(),
                "sleep",
                &previous_status,
                &AgentStatus::Asleep,
                vec![
                    format!("previous_run_id={previous_run_id:?}"),
                    format!("sleeping_until={sleeping_until:?}"),
                ],
            );
            guard.append_original_audit_event(event).await?;
        }
        if dispatch_run.is_some() {
            scheduler::apply_sleep_status_projection(&mut guard.state, sleeping_until);
        } else {
            scheduler::apply_sleep_projection(&mut guard.state, sleeping_until);
        }
        if dispatch_run.is_some() {
            guard.state.current_run_id = dispatch_run;
        }
        // Even an identical explicit deadline supersedes an idle poll's token.
        if posture_changed || sleeping_until.is_some() || previous_sleeping_until.is_some() {
            guard.persist_state(&self.runtime.inner.storage).await?;
        }
        Ok(Some(SleepTransition {
            state: guard.state.clone(),
            posture_changed,
        }))
    }

    #[cfg(test)]
    pub(super) async fn transition_run_loop_idle_to_sleep(
        &self,
        sleeping_until: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Option<SleepTransition>> {
        self.transition_run_loop_idle_to_sleep_with_replies(
            sleeping_until,
            &WaitingReplyQueue::default(),
        )
        .await
    }

    #[cfg(test)]
    pub(super) async fn transition_run_loop_idle_to_sleep_with_replies(
        &self,
        sleeping_until: Option<chrono::DateTime<Utc>>,
        waiting: &WaitingReplyQueue,
    ) -> Result<Option<SleepTransition>> {
        self.publish_idle_recheck(sleeping_until, waiting, &mut None)
            .await
    }

    pub(super) async fn publish_idle_recheck(
        &self,
        sleeping_until: Option<chrono::DateTime<Utc>>,
        waiting: &WaitingReplyQueue,
        idle_recheck: &mut Option<super::mutation_owner::PublicationToken>,
    ) -> Result<Option<SleepTransition>> {
        let mut guard = self.runtime.begin_mutation().await?;
        if matches!(guard.state.status, AgentStatus::Stopped) {
            return Ok(None);
        }
        if !waiting.is_current(&guard)? {
            return Ok(None);
        }
        // A new input or changed publication requires a fresh poll.
        for item in guard.queue.selections() {
            if !waiting.ids.contains(&item.id)
                && self
                    .runtime
                    .inner
                    .runtime_db
                    .provider_queue_parking(&guard.state.id, &item.id)?
                    .is_none_or(|parking| parking.not_before <= self.runtime.now())
            {
                return Ok(None);
            }
        }

        let previous_status = guard.state.status.clone();
        let previous_run_id = guard.state.current_run_id.clone();
        let previous_sleeping_until = guard.state.sleeping_until;
        // Only replace a recheck published by this idle loop. An explicit
        // sleep or a restart loses that proof.
        let owns_deadline = previous_sleeping_until.is_none()
            || previous_status != AgentStatus::Asleep
            || (idle_recheck.is_some()
                && *idle_recheck == Some(guard.capture_published_root()?.token));
        let next_sleeping_until = if !owns_deadline {
            match (previous_sleeping_until, sleeping_until) {
                (Some(current), Some(proposed)) => Some(current.min(proposed)),
                (Some(current), None) => Some(current),
                (None, proposed) => proposed,
            }
        } else {
            sleeping_until
        };
        let posture_changed = previous_status != AgentStatus::Asleep;
        if posture_changed {
            let event = Self::posture_decision(
                SleepTransitionBoundary::RunLoopIdle.as_str(),
                "sleep",
                &previous_status,
                &AgentStatus::Asleep,
                vec![
                    format!("previous_run_id={previous_run_id:?}"),
                    format!("sleeping_until={next_sleeping_until:?}"),
                ],
            );
            guard.append_original_audit_event(event).await?;
        }
        scheduler::apply_sleep_projection(&mut guard.state, next_sleeping_until);
        if posture_changed || previous_sleeping_until != guard.state.sleeping_until {
            guard.persist_state(&self.runtime.inner.storage).await?;
        }
        *idle_recheck = if owns_deadline && next_sleeping_until.is_some() {
            Some(guard.capture_published_root()?.token)
        } else {
            None
        };
        Ok(Some(SleepTransition {
            state: guard.state.clone(),
            posture_changed,
        }))
    }

    #[inline(never)]
    pub(super) fn poll(
        &self,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RunLoopPoll>> + Send + '_>>
    {
        Box::pin(async move {
            self.poll_with_waiting_replies(&mut WaitingReplyQueue::default())
                .await
        })
    }

    #[inline(never)]
    pub(super) fn poll_with_waiting_replies<'b>(
        &'b self,
        waiting: &'b mut WaitingReplyQueue,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<RunLoopPoll>> + Send + 'b>> {
        // Keep the terminal result out of the scheduler's deep transition
        // future. The final gate inside the mutation reservation still applies.
        match self.runtime.task_worktree_admission_closed() {
            Ok(false) => Box::pin(self.poll_inner(waiting)),
            Ok(true) => Box::pin(std::future::ready(Ok(RunLoopPoll::Shutdown))),
            Err(error) => Box::pin(std::future::ready(Err(error))),
        }
    }

    async fn poll_inner(&self, waiting: &mut WaitingReplyQueue) -> Result<RunLoopPoll> {
        let started_at = std::time::Instant::now();
        // A stale run ID is not in-flight work. Clear it before the projection
        // gate can defer the poll, without claiming or dispatching anything.
        self.reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
            .await?;
        // Contract 5080/4: the active workspace projection must validate
        // before any queue claim, for cold wakes and loaded dispatch alike.
        let projection_gate = {
            let mut guard = self.runtime.begin_mutation().await?;
            self.reconcile_projection_recovery_gate(&mut guard, false)
                .await?
        };
        if let Some(poll) = projection_gate {
            crate::diagnostics::record_scheduler_poll(poll.outcome_name(), started_at.elapsed());
            return Ok(poll);
        }
        self.runtime.reconcile_context_budget_stops().await?;
        self.runtime
            .publish_pending_source_revision_repair_briefs(&self.runtime.agent_id().await?)?;
        // One attempt per safe boundary, not per candidate/replan. A racing
        // expansion must not prevent the queue from making progress.
        Box::pin(self.runtime.emit_inbox_before_selection(waiting)).await?;
        let mut replans = 0;
        let mut provider_parked = std::collections::BTreeSet::new();
        let mut reply_revisions = None;
        loop {
            let candidate = {
                let mut guard = self.runtime.begin_mutation().await?;
                if self.runtime.inner.shutdown_requested.load(Ordering::SeqCst) {
                    drop(guard);
                    let poll = self.shutdown().await?;
                    crate::diagnostics::record_scheduler_poll(
                        poll.outcome_name(),
                        started_at.elapsed(),
                    );
                    return Ok(poll);
                }
                if guard.state.status == AgentStatus::Stopped {
                    let poll = RunLoopPoll::Stopped(guard.state.clone(), guard.queue.len());
                    crate::diagnostics::record_scheduler_poll(
                        poll.outcome_name(),
                        started_at.elapsed(),
                    );
                    return Ok(poll);
                }
                let request = super::work_reads::live_work_request();
                guard.prepare_owner_work_request(&request).await?;
                let work = guard.capture_work(&request)?;
                let root = guard.capture_published_root()?;
                let revisions = (
                    work.revision,
                    root.tasks.as_ref().map(|tasks| tasks.coverage().revision),
                    root.scheduling
                        .as_ref()
                        .map(|scheduling| scheduling.coverage().revision),
                );
                if reply_revisions.is_some_and(|previous| previous != revisions) {
                    for id in std::mem::take(&mut waiting.ids) {
                        provider_parked.remove(&id);
                    }
                }
                reply_revisions = Some(revisions);
                let wait_trigger_message_ids = work
                    .unresolved_wait_conditions()?
                    .into_iter()
                    .filter(|condition| {
                        condition.status == crate::types::WaitConditionStatus::Triggered
                    })
                    .filter_map(|condition| condition.trigger_message_id.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                let (message, wait_obligation) = self
                    .select_runtime_queue_message(
                        &mut guard,
                        &wait_trigger_message_ids,
                        &provider_parked,
                    )
                    .await?;
                let Some(message) = message else {
                    let head_id = guard
                        .queue
                        .selections()
                        .next()
                        .filter(|head| !waiting.ids.contains(&head.id))
                        .map(|head| head.id.clone());
                    if let Some(head_id) = head_id {
                        // The diagnostic observes one same-view qualified Queue body;
                        // it does not fall back to an unscoped history read.
                        let entry = self
                            .runtime
                            .with_idle_read(Some(&guard.state), |read| read.queue(&head_id))?;
                        if let Some(entry) = entry {
                            let event = self.pending_queue_head_starved_advisory_if_due(
                                &entry,
                                guard.queue.len(),
                            )?;
                            if let Some(event) = event {
                                guard.append_original_audit_event(event).await?;
                            }
                        }
                    }
                    if !waiting.ids.is_empty() {
                        waiting.token = Some(guard.capture_published_root()?.token);
                    }
                    let poll = RunLoopPoll::Idle;
                    crate::diagnostics::record_scheduler_poll(
                        poll.outcome_name(),
                        started_at.elapsed(),
                    );
                    return Ok(poll);
                };
                QueueCandidate {
                    message: *message.message,
                    selection: Some(message.selection),
                    prior_state: guard.state.clone(),
                    wait_obligation,
                    provider_parked: provider_parked.clone(),
                }
            };

            if self
                .runtime
                .suppress_repair_blocked_source(&candidate.message)?
            {
                provider_parked.insert(candidate.message.id.clone());
                continue;
            }
            match self.prepare_message(candidate.clone()).await? {
                // Parked entries (provider parking or not-runnable deferral)
                // stay queued durably and are skipped for the rest of this
                // poll so later legal inputs can still advance.
                PrepareMessageOutcome::ProviderParked(parked_event) => {
                    provider_parked.insert(candidate.message.id.clone());
                    if let Some(event) = parked_event {
                        // The original writer owns the qualified Audit body.
                        self.runtime.append_original_audit_event(event).await?;
                    }
                }
                PrepareMessageOutcome::WaitingReply => {
                    waiting.ids.insert(candidate.message.id.clone());
                    provider_parked.insert(candidate.message.id.clone());
                }
                PrepareMessageOutcome::DeferredUntilRunnable => {
                    provider_parked.insert(candidate.message.id.clone());
                }
                PrepareMessageOutcome::ProjectionRecoveryHeld => {
                    // This is an eligibility hold, not a disposition. Keep the
                    // original queue entry and its canonical execution intact.
                    waiting.ids.insert(candidate.message.id.clone());
                    provider_parked.insert(candidate.message.id.clone());
                }
                PrepareMessageOutcome::Poll(poll) => {
                    if let RunLoopPoll::Message(scheduled) = &poll {
                        self.runtime
                            .inner
                            .inbox_schedule
                            .dispatched(&scheduled.message);
                    }
                    crate::diagnostics::record_scheduler_poll(
                        poll.outcome_name(),
                        started_at.elapsed(),
                    );
                    return Ok(poll);
                }
                PrepareMessageOutcome::Replan
                    if replans + 1 < super::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS =>
                {
                    replans += 1;
                }
                PrepareMessageOutcome::Replan => {
                    let poll = self
                        .defer_or_quarantine_queue_head(
                            &candidate,
                            QueueHeadNoProgressCause::ReplanExhausted,
                        )
                        .await?;
                    crate::diagnostics::record_scheduler_poll(
                        poll.outcome_name(),
                        started_at.elapsed(),
                    );
                    return Ok(poll);
                }
            }
        }
    }

    async fn shutdown(&self) -> Result<RunLoopPoll> {
        let mut guard = self.runtime.begin_mutation().await?;
        guard.state.current_run_id = None;
        guard.persist_state(&self.runtime.inner.storage).await?;
        Ok(RunLoopPoll::Shutdown)
    }

    #[inline(never)]
    fn prepare_message(
        &self,
        candidate: QueueCandidate,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PrepareMessageOutcome>> + Send + '_>,
    > {
        Box::pin(self.prepare_message_inner(candidate))
    }

    async fn prepare_message_inner(
        &self,
        candidate: QueueCandidate,
    ) -> Result<PrepareMessageOutcome> {
        #[cfg(test)]
        let clock_fixture_permit = self
            .runtime
            .wait_clock_recovery_dispatch_gate_for_test()
            .await?;
        // Reply reconciliation can commit a terminal task transition. Finish
        // that write before entering the larger claim-planning future.
        let source = match self.prepare_message_source(&candidate).await? {
            ControlFlow::Continue(source) => source,
            ControlFlow::Break(outcome) => return Ok(outcome),
        };
        let claim = match self.plan_message(candidate.clone(), source).await {
            Ok(ControlFlow::Continue(claim)) => claim,
            Ok(ControlFlow::Break(outcome)) => return Ok(outcome),
            Err(error)
                if error
                    .downcast_ref::<super::resident_input_evidence::InputEvidenceReadError>()
                    .is_some_and(|error| {
                        matches!(
                            error,
                            super::resident_input_evidence::InputEvidenceReadError::MissingMandatory(
                                key
                            ) if key.family
                                == super::resident_input_evidence::InputEvidenceFamily::ToolExecution
                        )
                    }) =>
            {
                return Ok(PrepareMessageOutcome::Poll(
                    self.defer_or_quarantine_queue_head(
                        &candidate,
                        QueueHeadNoProgressCause::MandatoryToolExecutionEvidenceMissing,
                    )
                    .await?,
                ));
            }
            Err(error) => return Err(error),
        };
        let outcome = self.commit_message_claim(claim).await?;
        // Replans refund the cfg permit; only a real claimed dispatch consumes it.
        #[cfg(test)]
        if matches!(
            &outcome,
            PrepareMessageOutcome::Poll(RunLoopPoll::Message(_))
        ) {
            if let Some(permit) = clock_fixture_permit {
                permit.forget();
            }
        }
        Ok(outcome)
    }

    // Drop the planning future before entering the write phase, while keeping
    // its mutation reservation and the evidence fences in the prepared claim.
    #[inline(never)]
    fn plan_message(
        &self,
        candidate: QueueCandidate,
        source: PreparedMessageSource,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<MessagePlanning>> + Send + '_>>
    {
        Box::pin(self.plan_message_inner(candidate, source))
    }

    #[inline(never)]
    fn prepare_message_source<'b>(
        &'b self,
        candidate: &'b QueueCandidate,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = Result<ControlFlow<PrepareMessageOutcome, PreparedMessageSource>>,
                > + Send
                + 'b,
        >,
    > {
        Box::pin(self.prepare_message_source_inner(candidate))
    }

    async fn prepare_message_source_inner(
        &self,
        candidate: &QueueCandidate,
    ) -> Result<ControlFlow<PrepareMessageOutcome, PreparedMessageSource>> {
        let queue_entry = self
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest_for_preparation(&candidate.message.id)?;
        if queue_entry.as_ref().is_none_or(|entry| {
            !matches!(
                entry.status,
                QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
            )
        }) {
            let mut guard = self.runtime.begin_mutation().await?;
            if guard.committed_state() != &candidate.prior_state {
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
            }
            if guard
                .reconcile_unclaimable_queue_source(&candidate.message.id)
                .await?
            {
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                    RunLoopPoll::Idle,
                )));
            }
            return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
        }
        let selection = candidate.selection.as_ref();
        let prior_plain_delivery = selection.and_then(|proof| proof.prior_plain_delivery.as_ref());
        let recovery_admission = super::workspace_recovery::recovery_queue_admission(
            &candidate.prior_state,
            &candidate.message,
            queue_entry
                .as_ref()
                .expect("pending queue entry was validated"),
        );
        if recovery_admission == RecoveryQueueAdmission::Hold {
            return Ok(ControlFlow::Break(
                PrepareMessageOutcome::ProjectionRecoveryHeld,
            ));
        }
        let plain_delivery = recovery_admission == RecoveryQueueAdmission::IsolatedOperator
            || prior_plain_delivery.is_some()
            || selection.is_some_and(|proof| proof.plain_delivery_reason.is_some());
        if recovery_admission.requires_agent_home_work() && plain_delivery {
            // Degrading the source to lifecycle delivery erases the binding
            // that made it eligible for AgentHome in the first place.
            return Ok(ControlFlow::Break(
                PrepareMessageOutcome::ProjectionRecoveryHeld,
            ));
        }
        let mut persisted_message = candidate.message.clone();
        if plain_delivery {
            // This is a dispatch copy, never the canonical message or its CAS.
            persisted_message.turn_id = None;
            persisted_message.work_item_id = None;
            persisted_message.task_id = None;
            persisted_message.trigger_kind = None;
            persisted_message.source_refs.clear();
            persisted_message.correlation_id = None;
            persisted_message.causation_id = None;
            persisted_message.routing_context = None;
            persisted_message.metadata = None;
        }
        #[cfg(feature = "recovery-acceptance")]
        if super::recovery_acceptance::hold_task_result(self.runtime, &candidate.message)? {
            // Park only this original source before planning/claiming. The
            // scanner and all unrelated queue sources remain schedulable.
            return Ok(ControlFlow::Break(PrepareMessageOutcome::ProviderParked(
                None,
            )));
        }
        let isolated_legacy_execution_bindings = if queue_entry
            .as_ref()
            .is_some_and(|entry| entry.status == QueueEntryStatus::Queued)
        {
            let delivery = self
                .runtime
                .inner
                .runtime_db
                .agent_message_deliveries()
                .latest_for_message_preparation(&persisted_message.id)?;
            if let Some(delivery) = &delivery {
                if delivery
                    .caller
                    .principal_kind
                    .delivery_authority_version()
                    .is_some()
                    || delivery.message_authority_version.is_some()
                {
                    anyhow::ensure!(
                        delivery.matches_message_authority(persisted_message.authority_class),
                        "queued agent delivery does not match its recorded message authority"
                    );
                }
            }
            delivery.as_ref().is_some_and(|delivery| {
                super::agent_message_delivery::isolate_legacy_cross_agent_execution_bindings(
                    &mut persisted_message,
                    delivery,
                )
            })
        } else {
            false
        };
        if !plain_delivery {
            match self
                .runtime
                .reconcile_agent_message_reply(&persisted_message)
                .await?
            {
                super::tasks::ReplyReconciliation::Ready => {}
                super::tasks::ReplyReconciliation::Changed => {
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
                }
                // Receipt attachment notifies the scheduler. This is an in-flight
                // producer, not a failed canonical claim or a poison queue head.
                super::tasks::ReplyReconciliation::WaitingForReceipt => {
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                        RunLoopPoll::AuthorityBlocked,
                    )));
                }
            }
        }
        Ok(ControlFlow::Continue(PreparedMessageSource {
            persisted_message,
            recovery_admission,
            plain_delivery,
            isolated_legacy_execution_bindings,
            interrupted_queue_entry: queue_entry
                .is_some_and(|entry| entry.status == QueueEntryStatus::Interrupted),
        }))
    }

    async fn plan_message_inner(
        &self,
        candidate: QueueCandidate,
        source: PreparedMessageSource,
    ) -> Result<MessagePlanning> {
        let PreparedMessageSource {
            mut persisted_message,
            recovery_admission,
            plain_delivery,
            isolated_legacy_execution_bindings,
            interrupted_queue_entry,
        } = source;
        let prior_plain_delivery = candidate
            .selection
            .as_ref()
            .and_then(|proof| proof.prior_plain_delivery.as_ref());
        // Reply reconciliation can reenter the owner. From this point onward
        // all Work/Wait derivation and the claim reuse one reservation.
        let mut planning_guard = Some(self.runtime.begin_mutation().await?);
        let reply_role = if !plain_delivery
            && crate::wake_contract::is_agent_message(&persisted_message)
            && persisted_message.work_item_id.is_none()
        {
            Some(
                self.runtime
                    .register_task_query(super::task_queries::TaskQuerySpec {
                        reply_message_ids: &[persisted_message.id.as_str()],
                        ..Default::default()
                    })?,
            )
        } else {
            None
        };
        if let Some(role) = reply_role.as_ref() {
            let guard = planning_guard.as_mut().expect("planning reservation");
            guard.prepare_owner_task_query(role).await?;
            let request = guard.reply_work_owner_request(role, &persisted_message.id)?;
            guard.prepare_owner_work_request(&request).await?;
            // A concurrent committed write can drop the Work resident between
            // the named preparation above and this read (#5044); re-run the
            // same named preparation once before treating it as a failure.
            let owner = match guard.capture_reply_work_owner(role, &persisted_message.id) {
                Ok(owner) => owner,
                Err(error) if super::state_mutation::work_read_incomplete(&error) => {
                    guard.prepare_owner_work_request(&request).await?;
                    guard.capture_reply_work_owner(role, &persisted_message.id)?
                }
                Err(error) => return Err(error),
            };
            persisted_message.work_item_id = owner;
        }
        let preparation_roots = self.planner_preparation_roots(&persisted_message)?;
        let planning_now = self.runtime.now();
        let read = match planning_guard
            .as_mut()
            .expect("planning reservation")
            .prepare_scheduler_read(
                Some(&persisted_message),
                preparation_roots,
                std::collections::BTreeSet::from([persisted_message.id.clone()]),
                planning_now,
            )
            .await
        {
            Ok(read) => Box::new(read),
            Err(error) => {
                if let Some(invalid) = self.probe_invalid_interrupted_replay_source(
                    &persisted_message,
                    interrupted_queue_entry,
                )? {
                    drop(planning_guard.take());
                    if let Some(event) = scheduler::pending_interrupted_replay_source_advisory(
                        &self.runtime.inner.storage,
                        &persisted_message,
                        &invalid,
                    )? {
                        self.runtime.append_original_audit_event(event).await?;
                    }
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                        self.defer_or_quarantine_queue_head(
                            &candidate,
                            QueueHeadNoProgressCause::InterruptedReplaySourceInvalid,
                        )
                        .await?,
                    )));
                }
                return Err(error);
            }
        };
        let inputs = &read.inputs;
        if read.state.as_ref() != &candidate.prior_state
            || super::provider_recovery::captured_message(inputs, &candidate.message.id)?.as_ref()
                != Some(&candidate.message)
        {
            return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
        }
        if recovery_admission.requires_agent_home_work() {
            let id = candidate
                .message
                .work_item_id
                .as_deref()
                .expect("classified WorkItem source");
            let local_work = match read.work.work_item(id)? {
                Some(work) if recovery_admission == RecoveryQueueAdmission::AgentHomeTask => {
                    let task_id = candidate
                        .message
                        .task_id
                        .as_deref()
                        .expect("classified Task source");
                    match super::task_reads::task_record(&read.tasks, task_id) {
                        Ok(Some(task)) => super::workspace_recovery::is_new_agent_home_task(
                            &read.state,
                            &candidate.message,
                            task,
                            work,
                        ),
                        Ok(None) => false,
                        // Planning can exclude a Task with an invalid result
                        // dependency. Missing proof is a hold, not a bad claim.
                        Err(error)
                            if matches!(
                                error.downcast_ref::<super::resident_task::TaskReadError>(),
                                Some(super::resident_task::TaskReadError::NeedsPreparation(_))
                            ) =>
                        {
                            false
                        }
                        Err(error) => return Err(error),
                    }
                }
                Some(work) => super::workspace_recovery::is_new_agent_home_work(&read.state, work),
                None => false,
            };
            let only_local_waits = read
                .work
                .waits_triggered_by(&candidate.message.id)?
                .into_iter()
                .all(|wait| wait.work_item_id.as_deref() == Some(id));
            if !local_work || !only_local_waits {
                return Ok(ControlFlow::Break(
                    PrepareMessageOutcome::ProjectionRecoveryHeld,
                ));
            }
        }
        require_interrupted_source_allocations(inputs, &persisted_message.id)?;
        let projection = &read.projection;
        let prior_closure =
            RuntimeHandle::closure_decision_from_projection(&read.state, projection, None)?;
        let mut dispatch_plan = if plain_delivery {
            super::message_dispatch::MessageDispatchPlan::plain_queue_delivery(prior_closure)
        } else {
            self.runtime.build_message_dispatch_plan_from_captured(
                &persisted_message,
                prior_closure,
                &read.state,
                inputs,
                &read.work,
                &read.tasks,
            )?
        };
        let continuation_decision = scheduler::decide_next_action(
            projection,
            scheduler::SchedulerBoundary::RunLoop,
            scheduler::SchedulerInput::Message {
                message: &persisted_message,
                model_turn_allowed: dispatch_plan.model_turn_allowed,
                continuation_resolution: dispatch_plan.continuation_resolution.as_ref(),
            },
        );
        let mut claim_observation = CanonicalClaimObservation::default();
        let claim = if plain_delivery {
            self.plan_canonical_lifecycle_activation_claim(
                &persisted_message,
                scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
                    agent_id: persisted_message.agent_id.clone(),
                },
                inputs.execution_state_if_initialized()?,
                crate::domain::scheduler::SchedulerScenarioClass::Delivery,
                None,
                inputs,
                &read.work,
                &read.tasks,
            )
        } else {
            self.canonical_activation_plan(
                projection,
                &persisted_message,
                &dispatch_plan,
                continuation_decision.model_reentry,
                &mut claim_observation,
                inputs,
                &read.work,
                &read.state,
                &read.triggers.records,
                &read.tasks,
                &read.recovered_replies,
            )
        };
        if recovery_admission.requires_agent_home_work() {
            match &claim {
                Ok(CanonicalClaimOutcome::Plan(plan))
                    if plan.work_item_id == candidate.message.work_item_id => {}
                // The Task, WorkItem, and triggered waits were verified above.
                // Settlement does not grant another model turn.
                Ok(CanonicalClaimOutcome::ReduceOnly)
                    if recovery_admission == RecoveryQueueAdmission::AgentHomeTask => {}
                _ => {
                    return Ok(ControlFlow::Break(
                        PrepareMessageOutcome::ProjectionRecoveryHeld,
                    ));
                }
            }
        }
        let mut canonical_claim = match claim {
            Ok(CanonicalClaimOutcome::ReduceOnly) => None,
            Ok(CanonicalClaimOutcome::ConsumeSettledRecoverySource) => {
                drop(planning_guard.take());
                return self
                    .consume_settled_recovery_source(&candidate, &persisted_message)
                    .await
                    .map(ControlFlow::Break);
            }
            Ok(CanonicalClaimOutcome::Plan(plan)) => Some(plan),
            Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason,
            }) => {
                drop(planning_guard.take());
                if !self
                    .terminalize_rejected_queue_head(
                        &candidate,
                        &persisted_message,
                        scenario_class,
                        reason,
                        &claim_observation,
                    )
                    .await?
                {
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
                }
                // Terminalization notifies the scheduler, so the next poll can
                // advance past the rejected queue head in the same session.
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                    RunLoopPoll::Idle,
                )));
            }
            Ok(CanonicalClaimOutcome::WaitForReplyOwner) => {
                return Ok(ControlFlow::Break(PrepareMessageOutcome::WaitingReply));
            }
            Ok(CanonicalClaimOutcome::DeferUntilRunnable {
                scenario_class,
                reason,
            }) => {
                // A temporarily non-runnable canonical execution retains the
                // validated input (#3773). The durable Queued entry is the
                // retention obligation and the decision is recomputed on every
                // poll, so nothing is mutated here; the deduplicated advisory
                // is the observable evidence.
                if let Some(event) = scheduler::pending_deferred_activation_advisory(
                    &self.runtime.inner.storage,
                    &persisted_message,
                    scenario_class,
                    reason,
                )? {
                    // Reuse the planning owner instead of waiting on ourselves.
                    planning_guard
                        .as_mut()
                        .expect("planning reservation")
                        .append_original_audit_event(event)
                        .await?;
                }
                return Ok(ControlFlow::Break(
                    PrepareMessageOutcome::DeferredUntilRunnable,
                ));
            }
            Ok(CanonicalClaimOutcome::RetainQueued {
                scenario_class,
                reason,
            }) => {
                drop(planning_guard.take());
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                    self.defer_or_quarantine_queue_head(
                        &candidate,
                        QueueHeadNoProgressCause::RetainedAuthority {
                            scenario_class,
                            reason,
                        },
                    )
                    .await?,
                )));
            }
            Ok(CanonicalClaimOutcome::HardBlocker(blocker)) => {
                drop(planning_guard.take());
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                    self.defer_or_quarantine_queue_head(
                        &candidate,
                        QueueHeadNoProgressCause::HardBlocker(blocker),
                    )
                    .await?,
                )));
            }
            Err(error) => {
                return Err(error);
            }
        };
        if let Some(decision) = prior_plain_delivery {
            let execution = inputs
                .execution_state_if_initialized()?
                .context("plain queue replay has no canonical execution state")?;
            let plan = canonical_claim
                .as_ref()
                .context("plain queue replay has no Claim")?;
            let mut cursor =
                plan.execution_protocol
                    .commands
                    .iter()
                    .find_map(|command| match command {
                        crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(
                            admission,
                        ) => admission.attempt.recovery_of_attempt_id.as_deref(),
                        _ => None,
                    });
            let mut found = false;
            for _ in 0..execution.attempts.len() {
                let Some(attempt) = cursor.and_then(|id| execution.attempts.get(id)) else {
                    break;
                };
                if attempt.source_message_id.as_deref() != Some(persisted_message.id.as_str()) {
                    break;
                }
                if attempt.attempt_id == decision.activation_id {
                    found = attempt.recovery_of_attempt_id.is_none();
                    break;
                }
                cursor = attempt.recovery_of_attempt_id.as_deref();
            }
            anyhow::ensure!(
                found,
                "plain queue replay does not descend from its original Claim"
            );
        }
        let settle_reducer_only_wait =
            canonical_claim.is_none() && persisted_message.kind == MessageKind::TaskResult;
        let wait_transition = (!plain_delivery
            && (canonical_claim.is_some() || settle_reducer_only_wait))
            .then(|| {
                self.runtime
                    .wait_resolution_transition_for_message(&persisted_message, &read.work)
            })
            .transpose()?
            .flatten();
        if let Some(plan) = canonical_claim.as_mut() {
            // The guard and atomic claim must share the finalized wait fences.
            align_execution_claim_with_wait_transition(
                &mut plan.execution_protocol,
                wait_transition.as_ref(),
            )?;
        }
        if let Some(plan) = canonical_claim.as_ref() {
            let planned_attempt =
                plan.execution_protocol
                    .commands
                    .iter()
                    .find_map(|command| match command {
                        crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(
                            admission,
                        ) => Some(admission.attempt.clone()),
                        _ => None,
                    });
            let attempt = if let Some(attempt) = planned_attempt {
                attempt
            } else {
                self.runtime
                    .inner
                    .runtime_db
                    .transitions()
                    .load_execution_protocol_state_if_initialized(&persisted_message.agent_id)?
                    .and_then(|state| state.attempts.get(&plan.activation_id).cloned())
                    .ok_or_else(|| anyhow!("canonical model plan has no execution attempt"))?
            };
            match self.runtime.prepare_provider_turn_admission(
                &candidate.prior_state,
                &persisted_message,
                &attempt,
                inputs,
            )? {
                super::provider_admission::ProviderTurnGate::Bypass => {}
                super::provider_admission::ProviderTurnGate::Granted(admission) => {
                    dispatch_plan.provider_admission = Some(admission);
                }
                super::provider_admission::ProviderTurnGate::Parked(parked_event) => {
                    // Release the planning reservation before the caller opens
                    // the original Audit transaction. Committing here would
                    // wait on the same mutation owner and deadlock.
                    drop(planning_guard.take());
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::ProviderParked(
                        parked_event,
                    )));
                }
            }
        } else {
            self.runtime
                .inner
                .runtime_db
                .clear_provider_queue_parking(&persisted_message.agent_id, &persisted_message.id)?;
        }
        let prior_id = canonical_claim.as_ref().and_then(|plan| {
            plan.execution_protocol.commands.iter().find_map(|command| {
                if let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(
                    admission,
                ) = command
                {
                    admission.attempt.recovery_of_attempt_id.as_deref()
                } else {
                    None
                }
            })
        });
        // Exact-task bootstrap recovery requeues the input as Queued, but its
        // canonical predecessor still owns the replay source.
        let canonical_task_replay = prior_id.is_some()
            && canonical_claim.as_ref().is_some_and(|plan| {
                plan.scenario_class
                    == crate::domain::scheduler::SchedulerScenarioClass::ExactTaskRejoin
            });
        let replay_source_turn_id = if canonical_task_replay || interrupted_queue_entry {
            let attached_turn = if interrupted_queue_entry
                && self
                    .runtime
                    .inner
                    .runtime_db
                    .operator_aborted_input(&persisted_message.agent_id, &persisted_message.id)?
            {
                // An operator-aborted input is a durable negative replay
                // decision, handled by the same quarantine path as other
                // invalid interrupted sources below.
                Err(
                    crate::runtime_db::task_result_settlement::live_turn::InterruptedReplaySourceInvalid {
                        violation: "operator_aborted",
                        agent_id: persisted_message.agent_id.clone(),
                        activation_id: prior_id.unwrap_or_default().to_string(),
                        turn_id: None,
                        terminal_kind: None,
                    }.into(),
                )
            } else if let Some(prior_id) = prior_id {
                self.runtime
                    .inner
                    .runtime_db
                    .task_result_settlements()
                    .interrupted_attached_turn_id(
                        &persisted_message.agent_id,
                        prior_id,
                        &persisted_message.id,
                    )
            } else {
                Ok(None)
            };
            let attached_turn_id = match attached_turn {
                Ok(turn_id) => turn_id,
                Err(error) => {
                    // A poisoned (interrupted attempt, terminal turn)
                    // pair is deterministic local state: quarantine
                    // the queue head instead of failing the loop
                    // (#3607).
                    let Some(invalid) = error
                                .downcast_ref::<crate::runtime_db::task_result_settlement::live_turn::InterruptedReplaySourceInvalid>()
                            else {
                                return Err(error);
                            };
                    drop(planning_guard.take());
                    if let Some(event) = scheduler::pending_interrupted_replay_source_advisory(
                        &self.runtime.inner.storage,
                        &persisted_message,
                        invalid,
                    )? {
                        self.runtime.append_original_audit_event(event).await?;
                    }
                    self.runtime
                        .append_prepared_scheduling_advisories(&read.advisories)
                        .await?;
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                        self.defer_or_quarantine_queue_head(
                            &candidate,
                            QueueHeadNoProgressCause::InterruptedReplaySourceInvalid,
                        )
                        .await?,
                    )));
                }
            };
            attached_turn_id.or_else(|| persisted_message.turn_id.clone())
        } else {
            None
        };
        let task_result_replay = if persisted_message.kind == MessageKind::TaskResult {
            replay_source_turn_id
                .as_deref()
                .map(|source_turn_id| {
                    let source = inputs
                        .lookup_borrowed(
                            resident_input_evidence::InputEvidenceFamily::Message,
                            &persisted_message.id,
                        )?
                        .context("TaskResult replay original source is absent")?;
                    TaskResultReplayProjection::prepare(&self.runtime, source, source_turn_id)
                })
                .transpose()?
        } else {
            None
        };
        let recovered_projection = if let Some(prior_id) = prior_id {
            self.runtime
                .inner
                .runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized(&persisted_message.agent_id)?
                .and_then(|state| {
                    state
                        .attempts
                        .get(prior_id)
                        .filter(|prior| {
                            prior.source_message_id.as_deref()
                                == Some(persisted_message.id.as_str())
                        })
                        .and_then(|prior| prior.input_projection.clone())
                })
        } else {
            None
        };
        if let Some(projection) = recovered_projection {
            if let Some(plan) = canonical_claim.as_mut() {
                for command in &mut plan.execution_protocol.commands {
                    if let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(
                        admit,
                    ) = command
                    {
                        admit.attempt.input_projection = Some(projection.clone());
                    }
                }
            }
        } else if let Some(plan) = canonical_claim
            .as_mut()
            .filter(|_| replay_source_turn_id.is_none())
        {
            let mut admission_state = candidate.prior_state.clone();
            admission_state.current_turn_id = None;
            let attempt = plan
                .execution_protocol
                .commands
                .iter()
                .find_map(|command| match command {
                    crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(admit) => {
                        Some(&admit.attempt)
                    }
                    _ => None,
                })
                .ok_or_else(|| anyhow!("canonical claim has no execution admission"))?;
            let owner = attempt.turn_owner();
            // Charge the owner this Claim will admit, never the unrelated focus.
            admission_state.current_execution_binding =
                Some(crate::types::WorkItemExecutionBinding {
                    activation_id: Some(attempt.attempt_id.clone()),
                    admission_provenance: Some(ExecutionAdmissionProvenance::Canonical {
                        scenario_class: plan.scenario_class,
                        activation_id: attempt.attempt_id.clone(),
                    }),
                    source_message_id: persisted_message.id.clone(),
                    turn_id: persisted_message.turn_id.clone().unwrap_or_default(),
                    work_item_id: owner.work_item_id().map(ToString::to_string),
                    owner: Some(owner),
                    claimed_work_revision: attempt.admitted_fences.work_item_source_revision,
                });
            let admission_root = planning_guard
                .as_ref()
                .context("scheduler planning owner missing")?
                .capture_published_root()?;
            // The Ready capture can use the plan's root. Preparation takes its own reservation.
            drop(planning_guard.take());
            // Preserve ingress provenance; isolated caller bindings only affect dispatch.
            let projection = match Box::pin(self.runtime.prepare_input_projection(
                &candidate.message,
                &admission_state,
                dispatch_plan.continuation_resolution.as_ref(),
                Some(&admission_root),
            ))
            .await
            {
                Ok(projection) => projection,
                Err(error) if error.is::<super::context_capture::AdmissionContextChanged>() => {
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
                }
                Err(error) if error.is::<crate::context::ContextPlanningError>() => None,
                Err(error)
                    if super::resource_refresh::is_resource_preparation_conflict(&error)
                        || error
                            .chain()
                            .any(|cause| cause.is::<ContextResourceWritersActive>()) =>
                {
                    // No Claim exists yet. Leave the original input queued and
                    // release preparation before the run loop waits for resources.
                    tracing::debug!(agent_id = %candidate.message.agent_id,
                        message_id = %candidate.message.id, error = %error,
                        "deferring unclaimed input for context resource preparation");
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                        RunLoopPoll::ContextResourcesPending,
                    )));
                }
                Err(error)
                    if error.is::<super::context_capture::ContextPreparationRetryExhausted>() =>
                {
                    if !self
                        .interrupt_unclaimed_context_preparation(
                            &candidate,
                            &persisted_message,
                            &error,
                        )
                        .await?
                    {
                        return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
                    }
                    return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                        RunLoopPoll::ContextPreparationInterrupted,
                    )));
                }
                Err(error) => return Err(error),
            };
            let mut guard = self.runtime.begin_mutation().await?;
            let refreshed = Box::new(
                guard
                    .prepare_scheduler_read(
                        Some(&persisted_message),
                        self.planner_preparation_roots(&persisted_message)?,
                        std::collections::BTreeSet::from([persisted_message.id.clone()]),
                        planning_now,
                    )
                    .await?,
            );
            let refreshed_inputs = &refreshed.inputs;
            // Preparation can publish a larger cut without changing canonical
            // facts. Compare the original decision and its qualified inputs,
            // not the process-local publication generation.
            if refreshed.state != read.state
                || refreshed.projection != read.projection
                || refreshed.work.scope != read.work.scope
                || refreshed.work.revision != read.work.revision
                || refreshed.tasks.revision != read.tasks.revision
                || refreshed.scheduling.revision != read.scheduling.revision
                || refreshed.recovered_replies != read.recovered_replies
                || refreshed_inputs.execution != inputs.execution
                || inputs
                    .unavailable
                    .iter()
                    .any(|key| !refreshed_inputs.unavailable.contains(key))
                || inputs.message_turn_keys.iter().any(|(key, assignment)| {
                    refreshed_inputs.message_turn_keys.get(key) != Some(assignment)
                })
                || inputs
                    .turn_transcript_keys
                    .iter()
                    .any(|(key, transcripts)| {
                        refreshed_inputs.turn_transcript_keys.get(key) != Some(transcripts)
                    })
                || inputs
                    .recovery_source_absences
                    .iter()
                    .any(|(key, absence)| {
                        refreshed_inputs.recovery_source_absences.get(key) != Some(absence)
                    })
                || read
                    .tasks
                    .coverage
                    .recovery_sources
                    .iter()
                    .any(|(key, source)| {
                        refreshed.tasks.coverage.recovery_sources.get(key) != Some(source)
                    })
                || inputs.records.iter().any(|original| {
                    !refreshed_inputs
                        .records
                        .iter()
                        .any(|current| current.locator == original.locator)
                })
            {
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Replan));
            }
            let Some(projection) = projection else {
                guard.append_observation_audit_event(AuditEvent::legacy(
                    "input_context_admission_rejected",
                    serde_json::json!({
                        "agent_id": persisted_message.agent_id,
                        "message_id": persisted_message.id,
                        "work_item_id": plan.work_item_id,
                        "reason": "source_minimum_over_budget_or_original_unavailable",
                        "action": "split the input or explicitly adjust the context budget; source remains unclaimed",
                    }),
                )).await?;
                return Ok(ControlFlow::Break(PrepareMessageOutcome::Poll(
                    RunLoopPoll::AuthorityBlocked,
                )));
            };
            planning_guard = Some(guard);
            for command in &mut plan.execution_protocol.commands {
                if let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(admit) =
                    command
                {
                    admit.attempt.input_projection = Some(projection.clone());
                }
            }
        }
        if let Some(plan) = canonical_claim.as_ref() {
            dispatch_plan.execution_admission_provenance =
                Some(ExecutionAdmissionProvenance::Canonical {
                    scenario_class: plan.scenario_class,
                    activation_id: plan.activation_id.clone(),
                });
        }
        let effective_decision = if let Some(plan) = canonical_claim.as_ref() {
            let mut decision = scheduler::SchedulerDecision::new(
                scheduler::SchedulerDecisionKind::StartModelTurn,
                "canonical_activation_admitted",
            )
            .message(&persisted_message)
            .boundary(scheduler::SchedulerBoundary::RunLoop.as_str())
            .model_reentry(true)
            .evidence(format!("canonical_activation={}", plan.activation_id));
            if let Some(work_item_id) = plan.work_item_id.as_deref() {
                decision = decision.work_item_id(work_item_id);
            }
            decision
        } else {
            scheduler::SchedulerDecision::new(
                scheduler::SchedulerDecisionKind::ReduceMessageOnly,
                "canonical_reducer_only",
            )
            .message(&persisted_message)
            .boundary(scheduler::SchedulerBoundary::RunLoop.as_str())
            .model_reentry(false)
        };
        let scheduler_decision_events =
            scheduler::scheduler_decision_events(&persisted_message.agent_id, &effective_decision)?;
        planning_guard
            .as_mut()
            .context("scheduler planning owner missing")?
            .append_prepared_scheduling_advisories(&read.advisories)
            .await?;
        #[cfg(test)]
        {
            let hook = self
                .runtime
                .inner
                .claim_snapshot_before_commit
                .lock()
                .expect("claim snapshot hook poisoned")
                .take();
            if let Some(hook) = hook {
                // Competing test writers use the same owner as production.
                // Keep the old plan so claim OCC observes their publication.
                drop(planning_guard.take());
                hook(
                    self.runtime.clone(),
                    dispatch_plan.provider_admission.clone(),
                )
                .await?;
                planning_guard = Some(self.runtime.begin_mutation().await?);
            }
        }
        #[cfg(test)]
        if let Some((work_item_id, plan_status)) = self
            .runtime
            .take_claim_work_item_plan_status_before_commit()
        {
            // The injected competing writer uses the real owner. Release only
            // for this test hook, then retain the old plan for claim OCC.
            drop(planning_guard.take());
            self.runtime
                .update_work_item_fields(work_item_id, None, Some(plan_status), None, None, None)
                .await?;
            planning_guard = Some(self.runtime.begin_mutation().await?);
        }

        Ok(ControlFlow::Continue(Box::new(PreparedMessageClaim {
            candidate,
            planning_guard: planning_guard
                .take()
                .expect("claim reuses its planning reservation"),
            persisted_message,
            isolated_legacy_execution_bindings,
            canonical_claim,
            wait_transition,
            task_result_replay,
            replay_source_turn_id,
            dispatch_plan,
            effective_decision,
            scheduler_decision_events,
        })))
    }

    fn probe_invalid_interrupted_replay_source(
        &self,
        persisted_message: &MessageEnvelope,
        interrupted_queue_entry: bool,
    ) -> Result<
        Option<
            crate::runtime_db::task_result_settlement::live_turn::InterruptedReplaySourceInvalid,
        >,
    > {
        use crate::domain::execution_protocol::ExecutionAttemptState;
        use crate::runtime_db::task_result_settlement::live_turn::InterruptedReplaySourceInvalid;

        if !interrupted_queue_entry && persisted_message.kind != MessageKind::TaskResult {
            return Ok(None);
        }
        let Some(protocol) = self
            .runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&persisted_message.agent_id)?
        else {
            return Ok(None);
        };
        let superseded: std::collections::BTreeSet<&str> = protocol
            .attempts
            .values()
            .filter_map(|attempt| attempt.recovery_of_attempt_id.as_deref())
            .collect();
        let mut prior_attempts: Vec<&str> = protocol
            .attempts
            .values()
            .filter(|attempt| {
                attempt.agent_id == persisted_message.agent_id
                    && attempt.source_message_id.as_deref() == Some(persisted_message.id.as_str())
                    && attempt.state == ExecutionAttemptState::Interrupted
                    && !superseded.contains(attempt.attempt_id.as_str())
            })
            .map(|attempt| attempt.attempt_id.as_str())
            .collect();
        prior_attempts.sort_unstable();
        if interrupted_queue_entry
            && self
                .runtime
                .inner
                .runtime_db
                .operator_aborted_input(&persisted_message.agent_id, &persisted_message.id)?
        {
            return Ok(Some(InterruptedReplaySourceInvalid {
                violation: "operator_aborted",
                agent_id: persisted_message.agent_id.clone(),
                activation_id: prior_attempts
                    .last()
                    .copied()
                    .unwrap_or_default()
                    .to_string(),
                turn_id: None,
                terminal_kind: None,
            }));
        }
        for prior_id in prior_attempts {
            if let Err(err) = self
                .runtime
                .inner
                .runtime_db
                .task_result_settlements()
                .interrupted_attached_turn_id(
                    &persisted_message.agent_id,
                    prior_id,
                    &persisted_message.id,
                )
            {
                if let Ok(invalid) = err.downcast::<InterruptedReplaySourceInvalid>() {
                    return Ok(Some(invalid));
                }
            }
        }
        Ok(None)
    }

    #[inline(never)]
    fn commit_message_claim(
        &self,
        claim: Box<PreparedMessageClaim>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PrepareMessageOutcome>> + Send + '_>,
    > {
        Box::pin(self.commit_message_claim_inner(claim))
    }

    async fn commit_message_claim_inner(
        &self,
        claim: Box<PreparedMessageClaim>,
    ) -> Result<PrepareMessageOutcome> {
        let PreparedMessageClaim {
            candidate,
            planning_guard,
            persisted_message,
            isolated_legacy_execution_bindings,
            canonical_claim,
            wait_transition,
            task_result_replay,
            replay_source_turn_id,
            mut dispatch_plan,
            effective_decision,
            scheduler_decision_events,
        } = *claim;
        let (message, running_state, transition_commit, run_completion) = {
            let queue_record = QueueEntryRecord {
                message_id: candidate.message.id.clone(),
                agent_id: candidate.message.agent_id.clone(),
                priority: candidate.message.priority.clone(),
                status: QueueEntryStatus::Dequeued,
                created_at: candidate.message.created_at,
                updated_at: Utc::now(),
            };
            let run_id = crate::ids::run_id();
            let abort_token = CancellationToken::new();
            let abort_reason = Arc::new(StdMutex::new("operator_aborted".into()));
            let mut claim_audit_events = vec![
                scheduler_decision_events[0].clone(),
                scheduler_decision_events[1].clone(),
                AuditEvent::legacy(
                    "queue_entry_claimed",
                    serde_json::json!({
                        "message_id": queue_record.message_id,
                        "agent_id": queue_record.agent_id,
                        "status": QueueEntryStatus::Dequeued,
                        "run_id": run_id,
                    }),
                ),
            ];
            if isolated_legacy_execution_bindings {
                claim_audit_events.push(AuditEvent::legacy(
                    "agent_message_execution_bindings_isolated",
                    serde_json::json!({
                        "message_id": persisted_message.id,
                        "agent_id": persisted_message.agent_id,
                        "reason": "legacy_cross_agent_caller_bindings",
                    }),
                ));
            }
            let agent_id = candidate.message.agent_id.clone();
            {
                let mut guard = planning_guard;
                // This is the last admission check under the scheduler's
                // mutation reservation. The original loop remains in the
                // retirement fleet until any admitted run has finished.
                if self.runtime.task_worktree_admission_closed()? {
                    return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Shutdown));
                }
                if self.runtime.inner.shutdown_requested.load(Ordering::SeqCst) {
                    drop(guard);
                    return Ok(PrepareMessageOutcome::Poll(self.shutdown().await?));
                }
                if matches!(guard.state.status, AgentStatus::Stopped) {
                    return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Stopped(
                        guard.state.clone(),
                        guard.queue.len(),
                    )));
                }
                // Planning may yield to filesystem changes or a workspace
                // switch after the poll-time check. Revalidate under the
                // reservation used to commit the claim.
                if let Some(poll) = self
                    .reconcile_projection_recovery_gate(&mut guard, true)
                    .await?
                {
                    return Ok(PrepareMessageOutcome::Poll(poll));
                }
                let scheduling_request =
                    matches!(persisted_message.origin, MessageOrigin::Timer { .. }).then(|| {
                        super::resident_scheduling::SchedulingCaptureRequest {
                            include_live: true,
                            history_limit: 0,
                            required_keys: Default::default(),
                        }
                    });
                if let Some(request) = scheduling_request.as_ref() {
                    guard.prepare_owner_scheduling_only_request(request).await?;
                }
                let request = super::work_reads::live_work_request();
                guard.prepare_owner_work_request(&request).await?;
                let (work_token, _, work) = guard.capture_work_with_state(&request)?;
                let scheduling = scheduling_request
                    .as_ref()
                    .map(|request| guard.capture_scheduling_read(request))
                    .transpose()?;
                anyhow::ensure!(
                    scheduling
                        .as_ref()
                        .is_none_or(|read| read.token == work_token),
                    "Timer claim Scheduling and Work have different publications"
                );
                let wait_trigger_message_ids = work
                    .unresolved_wait_conditions()?
                    .into_iter()
                    .filter(|condition| {
                        condition.status == crate::types::WaitConditionStatus::Triggered
                    })
                    .filter_map(|condition| condition.trigger_message_id.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                let (selected_message, selected_wait_obligation) = self
                    .select_runtime_queue_message(
                        &mut guard,
                        &wait_trigger_message_ids,
                        &candidate.provider_parked,
                    )
                    .await?;
                let Some(claim_source) = selected_message else {
                    return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Idle));
                };
                if claim_source.message.id != candidate.message.id
                    || selected_wait_obligation != candidate.wait_obligation
                {
                    return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Idle));
                }
                if claim_source.message.as_ref() != &candidate.message
                    || candidate
                        .selection
                        .as_ref()
                        .is_some_and(|selection| selection != &claim_source.selection)
                {
                    return Ok(PrepareMessageOutcome::Replan);
                }
                let mut running_state = guard.state.clone();
                running_state.pending = guard.queue.len().saturating_sub(1);
                scheduler::apply_running_projection(&mut running_state, run_id.clone());
                running_state.last_wake_reason = Some(format!("{:?}", candidate.message.kind));
                let execution_protocol = canonical_claim
                    .as_ref()
                    .map(|plan| plan.execution_protocol.clone())
                    .unwrap_or_default();
                // Commit the wait fence that authorized this admission. A
                // newer Work view must cause OCC/replan, not replace its fence.
                let timer_wake_claim = scheduling
                    .as_ref()
                    .map(|read| {
                        super::timer_mutation_reads::TimerWakeClaimRead::from_selected(
                            &read.scheduling,
                            &work,
                            &persisted_message,
                        )
                    })
                    .transpose()?
                    .flatten()
                    .map(|read| read.claim);
                let mut attempt_audit_events = claim_audit_events.clone();
                if let Some(wait_transition) = wait_transition.as_ref() {
                    let mut wait_condition_ids =
                        Vec::with_capacity(1 + wait_transition.merged_wait_conditions.len());
                    wait_condition_ids.push(wait_transition.record.id.clone());
                    wait_condition_ids.extend(
                        wait_transition
                            .merged_wait_conditions
                            .iter()
                            .map(|wait| wait.id.clone()),
                    );
                    attempt_audit_events.push(AuditEvent::legacy(
                        "wait_conditions_resolved",
                        serde_json::json!({
                            "agent_id": persisted_message.agent_id,
                            "message_id": persisted_message.id,
                            "reason": "execution_admission",
                            "wait_condition_ids": wait_condition_ids,
                        }),
                    ));
                }
                let command = crate::runtime_db::transitions::QueueTransitionCommand {
                    agent_id: agent_id.clone(),
                    operation: crate::runtime_db::transitions::QueueOperation::Claim,
                    mutation: crate::runtime_db::transitions::QueueMutation::Consume(
                        queue_record.clone(),
                    ),
                    scheduler_claim_work_item: canonical_claim
                        .as_ref()
                        .and_then(|plan| plan.work_item_expectation.clone()),
                    agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                        expected: Some(Box::new(guard.state.clone())),
                        record: Box::new(running_state.clone()),
                    }),
                    message_evidence: Vec::new(),
                    transcript_entries: Vec::new(),
                    turn_record: None,
                    audit_events: attempt_audit_events,
                    notify_scheduler: false,
                    fault: self.runtime.take_claim_transition_fault(),
                    brief_evidence: Vec::new(),
                };
                // Selection under this guard already checked priority and
                // any wait/recovery override. The envelope was proven in
                // storage; a cold resident entry need not cache a copy.
                if !guard.queue.remove_by_id(&candidate.message.id) {
                    return Ok(PrepareMessageOutcome::Replan);
                }
                guard.current_run_abort = Some(CurrentRunAbortHandle {
                    run_id: run_id.clone(),
                    token: abort_token.clone(),
                    reason: abort_reason.clone(),
                });
                // Retain the original run before the SQL attempt can ACK and
                // yield during installation. An error/cancelled claim future
                // drops this guard: its physical processing never started.
                self.runtime.inner.control_cancellations.run(
                    run_id.clone(),
                    abort_token.clone(),
                    abort_reason.clone(),
                    canonical_claim
                        .as_ref()
                        .map(|plan| plan.activation_id.clone()),
                    persisted_message.id.clone(),
                )?;
                let run_completion = self
                    .runtime
                    .inner
                    .control_cancellations
                    .run_completion(&run_id)
                    .expect("just registered original run");
                let commit_result = {
                    let mut prepared =
                        crate::runtime_db::transitions::PreparedQueueTransition::new(command);
                    prepared.claim_source = Some(Box::new(claim_source));
                    prepared.execution_protocol = execution_protocol;
                    prepared.wait_transition = wait_transition.clone();
                    prepared.extra_wait_conditions = wait_transition
                        .as_ref()
                        .map(|transition| transition.merged_wait_conditions.clone())
                        .unwrap_or_default();
                    prepared.timer_wake_claim = timer_wake_claim;
                    guard.commit_prepared_queue(run_id.clone(), prepared).await
                };
                let commit = match commit_result {
                    Ok(commit) => commit,
                    Err(error) => {
                        if crate::runtime_db::retryable_state_transition_conflict(&error)
                            .is_some_and(|conflict| conflict.domain() == "scheduler_claim_source")
                            || scheduler_work_item_claim_conflict(&error)
                            || scheduler_wait_snapshot_conflict(&error, wait_transition.as_ref())
                        {
                            drop(guard);
                            return Ok(PrepareMessageOutcome::Replan);
                        }
                        let can_retry = super::retryable_enqueue_conflict(&error, &agent_id);
                        if !can_retry {
                            return Err(error);
                        }
                        drop(guard);
                        if !self
                            .runtime
                            .refresh_enqueue_agent_state_baseline(&agent_id)
                            .await?
                        {
                            return Err(error);
                        }
                        // The outer bounded replan captures the new root and
                        // derives a fresh source ordinal and execution command.
                        return Ok(PrepareMessageOutcome::Replan);
                    }
                };
                if !commit.applied {
                    return if guard
                        .reconcile_unclaimable_queue_source(&candidate.message.id)
                        .await?
                    {
                        Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Idle))
                    } else {
                        Ok(PrepareMessageOutcome::Replan)
                    };
                }
                let mut claimed_message = persisted_message.clone();
                if let Some(replay) = task_result_replay {
                    replay.apply_to_dispatch(&mut claimed_message);
                    dispatch_plan.task_result_replay = Some(replay);
                } else if let Some(source_turn_id) = replay_source_turn_id.as_ref() {
                    claimed_message
                        .source_refs
                        .insert("replay_source_turn_id".into(), source_turn_id.clone());
                    claimed_message.source_refs.insert(
                        "replay_reason".into(),
                        "interrupted_queue_claim_reentry".into(),
                    );
                }
                (claimed_message, running_state, commit, run_completion)
            }
        };
        self.runtime
            .apply_transition_commit(transition_commit)
            .await;
        // Reply waiters and additional results share the bounded post-start
        // selection before their source-specific admission commits.

        Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Message(
            ScheduledMessage {
                message,
                running_state,
                dispatch_plan,
                scheduler_decision: effective_decision,
                run_completion,
            },
        )))
    }

    fn provably_stale_correlated_wait(
        &self,
        candidate: &scheduler::CanonicalActivationCandidate,
        message: &MessageEnvelope,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
        work: &super::resident_work::CapturedWork,
    ) -> Result<bool> {
        let scheduler::CanonicalActivationCandidate::ExactWaitResume {
            expected_work_item_id,
            correlated_wait: Some(wait_id),
        } = candidate
        else {
            return Ok(false);
        };
        let durable_wait = work
            .unresolved_wait_conditions()?
            .into_iter()
            .find(|condition| {
                condition.id == *wait_id
                    && condition.work_item_id.as_deref() == expected_work_item_id.as_deref()
            });
        if durable_wait.as_ref().is_none_or(|condition| {
            !matches!(
                condition.status,
                crate::types::WaitConditionStatus::Active
                    | crate::types::WaitConditionStatus::Triggered
            ) || (condition.status == crate::types::WaitConditionStatus::Triggered
                && condition.trigger_message_id() != Some(message.id.as_str()))
        }) {
            return Ok(true);
        }
        if let Some(work_item_id) = expected_work_item_id {
            if matches!(
                inputs.execution_work_item(work_item_id)?,
                super::resident_input_evidence::ObservedWorkExecution::Pruned
            ) {
                return Ok(true);
            }
            if let Some(execution) = inputs.execution_state_if_initialized()? {
                if execution.work_items.get(work_item_id).is_some_and(|work| {
                    !matches!(
                        &work.state,
                        crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                            wait,
                            ..
                        } if wait.wait_id == *wait_id
                    )
                }) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn provably_stale_task_rejoin(
        &self,
        candidate: &scheduler::CanonicalActivationCandidate,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
        captured_work: &super::resident_work::CapturedWork,
    ) -> Result<bool> {
        let scheduler::CanonicalActivationCandidate::ExactTaskRejoin {
            task_id,
            work_item_id,
        } = candidate
        else {
            return Ok(false);
        };
        if matches!(
            inputs.execution_work_item(work_item_id)?,
            super::resident_input_evidence::ObservedWorkExecution::Pruned
        ) {
            return Ok(true);
        }
        let Some(execution) = inputs.execution_state_if_initialized()? else {
            return Ok(false);
        };
        let Some(work) = execution.work_items.get(work_item_id) else {
            // Once the unified partition exists, an exact task rejoin can only
            // resume an open WorkItem owned by that partition. A completing or
            // completed WorkItem cannot regain execution authority even when a
            // pre-cutover resolved task wait still references it.
            if captured_work
                .work_item(work_item_id)?
                .is_none_or(|work_item| work_item.state != WorkItemState::Open)
            {
                return Ok(true);
            }
            // Open pre-cutover WorkItems may still reference a legacy scheduler
            // Waiting mirror, but they are only provably orphaned when no exact
            // durable task wait remains for the same WorkItem.
            let exact_wait_exists =
                captured_work
                    .waits_for_task(task_id)?
                    .into_iter()
                    .any(|condition| {
                        condition.work_item_id.as_deref() == Some(work_item_id.as_str())
                            && matches!(
                                condition.status,
                                WaitConditionStatus::Active
                                    | WaitConditionStatus::Triggered
                                    | WaitConditionStatus::Resolved
                            )
                            && condition.kind == crate::types::WaitConditionKind::Task
                    });
            return Ok(!exact_wait_exists);
        };
        let crate::domain::execution_protocol::WorkItemExecutionState::Waiting { wait, .. } =
            &work.state
        else {
            return Ok(false);
        };
        let current_wait = captured_work
            .waits_for_task(task_id)?
            .into_iter()
            .find(|condition| {
                condition.id == wait.wait_id
                    && condition.work_item_id.as_deref() == Some(work_item_id.as_str())
            });
        Ok(current_wait.is_none_or(|condition| {
            !matches!(
                condition.status,
                crate::types::WaitConditionStatus::Active
                    | crate::types::WaitConditionStatus::Triggered
                    | crate::types::WaitConditionStatus::Resolved
            ) || condition.kind != crate::types::WaitConditionKind::Task
                || !condition.wake_sources.iter().any(|source| {
                    matches!(
                        source,
                        crate::types::WakeSource::TaskResult {
                            task_id: expected_task_id,
                        } if expected_task_id == task_id
                    )
                })
        }))
    }

    #[cfg(test)]
    fn task_result_record_is_deliverable(
        &self,
        agent_id: &str,
        record: &crate::runtime_db::TaskResultSettlementRecord,
        source_message_id: Option<&str>,
    ) -> Result<bool> {
        // Exhaustion rejects new roots, not the interrupted snapshot of an
        // already charged root. Canonical claim still checks its replay fences.
        if record.recovery_paused_at.is_some() {
            let settlements = self.runtime.inner.runtime_db.task_result_settlements();
            let charged_replay = if let Some(source_message_id) = source_message_id {
                settlements
                    .recovery_root_is_charged(record, &canonical_activation_id(source_message_id))?
                    && settlements
                        .interrupted_admitted_result_anchor(
                            agent_id,
                            &record.message_id,
                            self.runtime.now(),
                        )?
                        .as_deref()
                        == Some(source_message_id)
            } else {
                false
            };
            if !charged_replay {
                return Ok(false);
            }
        }
        let active = self
            .runtime
            .inner
            .storage
            .active_wait_conditions_for_agent(agent_id)?;
        self.task_result_record_is_deliverable_with_waits_and_source(
            agent_id,
            record,
            &active,
            source_message_id,
        )
    }

    #[cfg(test)]
    fn task_result_record_is_deliverable_with_waits_and_source(
        &self,
        agent_id: &str,
        record: &crate::runtime_db::TaskResultSettlementRecord,
        active_waits: &[WaitConditionRecord],
        source_message_id: Option<&str>,
    ) -> Result<bool> {
        anyhow::ensure!(
            record.agent_id == agent_id,
            "TaskResult settlement scope differs"
        );
        if self
            .runtime
            .inner
            .storage
            .read_message_by_id(&record.message_id)?
            .as_ref()
            .and_then(crate::wake_contract::agent_message_reply_reference)
            .is_some()
            && !self
                .runtime
                .inner
                .runtime_db
                .task_result_settlements()
                .reply_source_is_recoverable(record)?
        {
            return Ok(false);
        }
        let task = self
            .runtime
            .inner
            .storage
            .latest_task_record(&record.task_id)?;
        if !task.as_ref().is_some_and(|task| {
            task.agent_id == record.agent_id
                && task.effective_work_item_id() == record.work_item_id.as_deref()
                && super::task_state_reducer::is_terminal_task_status(&task.status)
                && task.rejoin_fence().is_ok_and(|fence| {
                    fence.generation == record.rejoin_generation && fence.source == record.source
                })
        }) {
            return Ok(false);
        }
        Ok(!active_waits.iter().any(|wait| {
            wait.work_item_id == record.work_item_id
                && !(wait.kind == crate::types::WaitConditionKind::Task
                    && source_message_id.is_some_and(|id| wait.trigger_message_id() == Some(id)))
        }))
    }

    fn is_waiting_agent_reply(
        &self,
        message: &MessageEnvelope,
        tasks: &super::resident_task::CapturedTasks,
        work_item_id: &str,
    ) -> Result<bool> {
        use crate::types::{AgentMessageDeliveryOutcome, AgentMessageDeliveryState};
        if !crate::wake_contract::is_agent_message(message)
            || !tasks.coverage.reply_result_ids.get(&message.id).is_some_and(|ids| {
                ids.iter().any(|id| {
                    tasks.coverage.unsettled_result_ids.contains(id)
                        && tasks.coverage.result_metadata.get(id).is_some_and(|record| {
                            record.work_item_id.as_deref() == Some(work_item_id)
                                && record.state == crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending
                        })
                })
            })
        {
            return Ok(false);
        }
        let delivery_id = message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("agent_message_delivery"))
            .and_then(|delivery| delivery.get("delivery_id"))
            .and_then(serde_json::Value::as_str);
        let delivery = self
            .runtime
            .inner
            .runtime_db
            .agent_message_deliveries()
            .latest_for_message_preparation(&message.id)?;
        Ok(delivery.is_some_and(|delivery| {
            delivery.outcome == AgentMessageDeliveryOutcome::Accepted
                && delivery.state == AgentMessageDeliveryState::Queued
                && delivery.activation_id.is_none()
                && delivery.turn_id.is_none()
                && delivery.message_id.as_deref() == Some(message.id.as_str())
                && delivery_id == Some(delivery.delivery_id.as_str())
                && delivery.target_agent_id == tasks.scope.agent_id
                && delivery
                    .expected_incarnation
                    .is_none_or(|incarnation| incarnation == tasks.scope.identity_incarnation)
                && delivery.routing_context == message.routing_context
                && delivery.caller.origin == message.origin
                && delivery.matches_message_authority(message.authority_class)
                && Some(delivery.caller.delivery_surface) == message.delivery_surface
                && Some(delivery.caller.admission_context) == message.admission_context
        }))
    }

    /// True when `message` is the recorded explicit reply outcome of the
    /// AgentMessageWait task identified by `wait_task_id` (#5858). This
    /// correlates a queued peer reply with the durable wait it settled
    /// without trusting the wait's trigger message id, which points at the
    /// settlement task result rather than the reply.
    fn message_wait_reply_correlates(
        &self,
        wait_task_id: Option<&str>,
        message: &MessageEnvelope,
    ) -> Result<bool> {
        let Some(wait_task_id) = wait_task_id else {
            return Ok(false);
        };
        Ok(self
            .runtime
            .inner
            .runtime_db
            .agent_message_deliveries()
            .message_wait_reply_message_id(wait_task_id)?
            .is_some_and(|reply_message_id| reply_message_id == message.id))
    }

    fn canonical_activation_plan(
        &self,
        projection: &scheduler::SchedulerProjection,
        message: &MessageEnvelope,
        dispatch_plan: &MessageDispatchPlan,
        model_reentry: bool,
        observation: &mut CanonicalClaimObservation,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
        captured_work: &super::resident_work::CapturedWork,
        state: &AgentState,
        triggers: &[ExternalTriggerRecord],
        captured_tasks: &super::resident_task::CapturedTasks,
        recovered_replies: &std::collections::BTreeSet<String>,
    ) -> Result<CanonicalClaimOutcome> {
        let existing_execution = inputs.execution_state_if_initialized()?;
        anyhow::ensure!(
            captured_tasks.scope == captured_work.scope
                && captured_work.scope == inputs.scope
                && captured_tasks.scope.agent_id == message.agent_id,
            "canonical activation captured scopes differ"
        );
        if message.kind == MessageKind::TaskStatus {
            if let Some(reason) = dispatch_plan.task_status_rejection_reason() {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class:
                        crate::domain::scheduler::SchedulerScenarioClass::ReducerOnlyCandidates,
                    reason,
                });
            }
        }
        if message.kind == MessageKind::TaskResult
            && scheduler::matching_wait_conditions(projection, message).is_empty()
            && captured_tasks.coverage.result_metadata.values().any(|record| {
                record.message_id == message.id
                    && Some(record.task_id.as_str()) == message.task_id.as_deref()
                    && record.state == crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
            })
        {
            // A delivered batch is not another activation grant; exact waiters remain independent.
            return Ok(CanonicalClaimOutcome::ReduceOnly);
        }
        if matches!(
            &message.origin,
            MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
        ) {
            let delivery = super::task_reads::task_result_recovery_delivery(
                message,
                captured_tasks,
                captured_work,
                recovered_replies,
            )?;
            if !matches!(
                delivery,
                super::task_reads::TaskResultRecoveryDelivery::Deliverable
            ) {
                if let super::task_reads::TaskResultRecoveryDelivery::BudgetRejected(_record) =
                    delivery
                {
                    #[cfg(feature = "recovery-acceptance")]
                    super::recovery_acceptance::budget_rejected(
                        self.runtime,
                        _record,
                        Some(&message.id),
                    )?;
                }
                if super::task_reads::settled_recovery_source(message, captured_tasks)? {
                    return Ok(CanonicalClaimOutcome::ConsumeSettledRecoverySource);
                }
                return Ok(CanonicalClaimOutcome::ReduceOnly);
            }
        }
        if crate::wake_contract::agent_message_reply_reference(message).is_some() {
            return Ok(CanonicalClaimOutcome::ReduceOnly);
        }
        if super::task_reads::dispatch_result_is_invalid(captured_tasks, message)? {
            // Only the original typed Result predicate may settle this source.
            // Its foreign/unavailable raw Task target cannot authorize a claim.
            return Ok(CanonicalClaimOutcome::ReduceOnly);
        }
        let task = match &dispatch_plan.task {
            Ok(task) => task.as_ref(),
            Err(_) => return Ok(CanonicalClaimOutcome::ReduceOnly),
        };
        let repaired_wait = matches!(
            &message.origin,
            MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
        )
        .then(|| {
            super::task_reads::exact_waiter_recovery_wait(message, captured_tasks, captured_work)
        })
        .transpose()?
        .flatten();
        let candidate = if let Some(wait) = &repaired_wait {
            Some(scheduler::CanonicalActivationCandidate::ExactWaitResume {
                expected_work_item_id: message.work_item_id.clone(),
                correlated_wait: Some(wait.id.clone()),
            })
        } else {
            scheduler::canonical_activation_candidate(
                message,
                dispatch_plan.continuation_resolution.as_ref(),
                task,
            )?
        };
        let Some(candidate) = candidate else {
            return Ok(if model_reentry {
                CanonicalClaimOutcome::RejectQueued {
                    scenario_class:
                        crate::domain::scheduler::SchedulerScenarioClass::ReducerOnlyCandidates,
                    reason: "canonical_model_reentry_candidate_unclassified",
                }
            } else {
                CanonicalClaimOutcome::ReduceOnly
            });
        };
        let scenario_class = candidate.scenario_class();
        observation.candidate = Some(candidate.clone());
        let stale_correlated_wait =
            self.provably_stale_correlated_wait(&candidate, message, inputs, captured_work)?;
        let stale_task_rejoin =
            self.provably_stale_task_rejoin(&candidate, inputs, captured_work)?;
        if let scheduler::CanonicalActivationCandidate::ExactTaskRejoin { task_id, .. } = &candidate
        {
            if super::task_reads::dispatch_task_record(captured_tasks, task_id)?
                .and_then(|task| tasks::task_rejoin_fence(task).ok())
                .is_none()
            {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_task_rejoin_contract_missing_or_invalid",
                });
            }
        }
        let original_candidate = candidate.clone();
        let interrupted_exact_wait = self.interrupted_exact_wait_recovery(
            message,
            existing_execution.as_ref(),
            captured_tasks,
            captured_work,
        )?;
        if interrupted_exact_wait.is_none()
            && existing_execution.as_ref().is_some_and(|state| {
                state.attempts.values().any(|attempt| {
                    attempt.source_message_id.as_deref() == Some(message.id.as_str())
                        && matches!(
                            attempt.source.identity,
                            crate::domain::execution_protocol::ExecutionSourceIdentity::TriggeredWait { .. }
                        )
                })
            })
            && self
                .runtime
                .inner
                .runtime_db
                .provider_queue_parking(&message.agent_id, &message.id)?
                .is_some()
        {
            // Parking cannot turn an expired/replaced exact continuation into
            // a fresh TaskResult or lifecycle activation with a different owner.
            return Ok(canonical_claim_hard_blocker(
                scenario_class,
                "canonical_parked_wait_replay_invalid",
            ));
        }
        let mut scenario = match &interrupted_exact_wait {
            Some((scenario, _)) => Some(scenario.clone()),
            None => {
                scheduler::resolve_canonical_activation_scenario(projection, message, candidate)?
            }
        };
        if scenario.is_none() && task.is_some_and(TaskRecord::terminal_reentry) {
            if let scheduler::CanonicalActivationCandidate::ExactTaskRejoin {
                task_id,
                work_item_id,
            } = &original_candidate
            {
                scenario = Some(scheduler::CanonicalActivationScenario::ExactTaskRejoin {
                    task_id: task_id.clone(),
                    work_item_id: work_item_id.clone(),
                    wait_id: None,
                });
            }
        }
        let Some(mut scenario) = scenario else {
            if original_candidate
                == scheduler::CanonicalActivationCandidate::UnboundTaskResultWaitOrReduce
            {
                return Ok(CanonicalClaimOutcome::ReduceOnly);
            }
            if matches!(
                original_candidate,
                scheduler::CanonicalActivationCandidate::ExactTaskRejoin { .. }
            ) && task.is_some_and(|task| {
                crate::runtime::task_state_reducer::is_terminal_task_status(&task.status)
                    && !task.terminal_reentry()
            }) {
                // A terminal result without independent re-entry authority is
                // still durable input. Reduce it into the result settlement
                // ledger without consuming an unrelated wait or opening a
                // model turn. A later canonical activation for the same owner
                // will bind and deliver the pending result.
                return Ok(CanonicalClaimOutcome::ReduceOnly);
            }
            if stale_task_rejoin {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_task_rejoin_stale",
                });
            }
            if stale_correlated_wait {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_correlated_wait_stale",
                });
            }
            if let scheduler::CanonicalActivationCandidate::ExactTaskRejoin {
                work_item_id, ..
            } = &original_candidate
            {
                if inputs.execution_state_if_initialized()?.is_some()
                    && !matches!(
                        inputs.execution_work_item(work_item_id)?,
                        super::resident_input_evidence::ObservedWorkExecution::Present(_)
                    )
                {
                    return Ok(CanonicalClaimOutcome::RejectQueued {
                        scenario_class,
                        reason: "canonical_wait_execution_authority_missing",
                    });
                }
            }
            return Ok(canonical_claim_hard_blocker(
                scenario_class,
                "canonical_activation_scenario_unresolved",
            ));
        };

        // #5858: a plain peer reply can complete an AgentMessageWait task via
        // reply reconciliation while its own queue entry stays unclaimed. The
        // wait's recorded trigger then points at the settlement task result,
        // and the reply itself carries no WorkItem binding, so the resolver
        // classifies it as InternalFollowup. Upgrade it to the exact wait
        // resume when the WorkItem's execution record still fences on that
        // wait and the reply is the recorded outcome of the wait's subject
        // task: the durable wait state authorizes the resume, and without the
        // upgrade the claim defers forever behind a Waiting record that no
        // later wake replans.
        if let scheduler::CanonicalActivationScenario::InternalFollowup { work_item_id } = &scenario
        {
            if let super::resident_input_evidence::ObservedWorkExecution::Present(record) =
                inputs.execution_work_item(work_item_id)?
            {
                if let crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                    wait,
                    ..
                } = &record.state
                {
                    if let Some(condition) = self
                        .runtime
                        .inner
                        .runtime_db
                        .wait_conditions()
                        .latest_for_agent(&message.agent_id)?
                        .into_iter()
                        .find(|condition| condition.id == wait.wait_id)
                    {
                        let wait_task_id = condition
                            .wake_sources
                            .iter()
                            .find_map(|source| match source {
                                crate::types::WakeSource::TaskResult { task_id } => {
                                    Some(task_id.clone())
                                }
                                _ => None,
                            })
                            .or_else(|| condition.subject_ref.clone());
                        if condition.kind == crate::types::WaitConditionKind::Task
                            && matches!(
                                condition.status,
                                WaitConditionStatus::Triggered | WaitConditionStatus::Resolved
                            )
                        {
                            let correlates = self
                                .message_wait_reply_correlates(wait_task_id.as_deref(), message)?;
                            if correlates {
                                {
                                    scenario =
                                        scheduler::CanonicalActivationScenario::ExactWaitResume {
                                            owner:
                                                crate::domain::scheduler::SchedulerOwner::WorkItem {
                                                    work_item_id: work_item_id.clone(),
                                                },
                                            wait_id: condition.id.clone(),
                                        };
                                }
                            }
                        }
                    }
                }
            }
        }

        observation.scenario = Some(scenario.clone());
        if let Some(id) = scenario.work_item_id() {
            match inputs.execution_work_item(id)? {
                super::resident_input_evidence::ObservedWorkExecution::Present(record) => {
                    if existing_execution
                        .as_ref()
                        .and_then(|state| state.work_items.get(id))
                        != Some(record)
                    {
                        return Err(anyhow!(
                            "qualified execution Work differs from its captured projection"
                        ));
                    }
                }
                super::resident_input_evidence::ObservedWorkExecution::Absent => {}
                super::resident_input_evidence::ObservedWorkExecution::Pruned => {
                    return Ok(CanonicalClaimOutcome::RejectQueued {
                        scenario_class,
                        reason: "canonical_execution_work_item_pruned",
                    });
                }
            }
        }
        if scenario.work_item_id().is_none() {
            return self.plan_canonical_lifecycle_activation_claim(
                message,
                scenario,
                existing_execution,
                scenario_class,
                interrupted_exact_wait.map(|(_, attempt)| attempt),
                inputs,
                captured_work,
                captured_tasks,
            );
        }
        if let scheduler::CanonicalActivationScenario::ExactTaskRejoin {
            work_item_id,
            wait_id,
            ..
        } = &mut scenario
        {
            if wait_id.is_none() {
                let matching_waits = captured_work
                    .waits_triggered_by(&message.id)?
                    .into_iter()
                    .filter(|condition| {
                        condition.work_item_id.as_deref() == Some(work_item_id.as_str())
                            && condition.status == WaitConditionStatus::Resolved
                            && condition.kind == crate::types::WaitConditionKind::Task
                            && scheduler::message_matches_wait_condition(message, condition)
                    })
                    .map(|condition| condition.id.clone())
                    .collect::<Vec<_>>();
                if let [authoritative_wait_id] = matching_waits.as_slice() {
                    *wait_id = Some(authoritative_wait_id.clone());
                }
            }
        }

        observation.scenario = Some(scenario.clone());
        let work_item_id = scenario
            .work_item_id()
            .expect("WorkItem scenario has a WorkItem owner");
        observation.canonical_execution = existing_execution
            .as_ref()
            .and_then(|state| state.work_items.get(work_item_id))
            .cloned();
        let Some(work_item) = captured_work.work_item(work_item_id)?.cloned() else {
            return Ok(
                if matches!(
                    scenario,
                    scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput { .. }
                ) {
                    CanonicalClaimOutcome::RetainQueued {
                        scenario_class,
                        reason: "explicit_binding_work_item_missing",
                    }
                } else {
                    CanonicalClaimOutcome::RejectQueued {
                        scenario_class,
                        reason: "canonical_work_item_missing",
                    }
                },
            );
        };
        observation.work_item_revision = Some(work_item.revision);
        if work_item.agent_id != message.agent_id {
            return Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason: "canonical_work_item_not_open_same_agent",
            });
        }
        if work_item.state != crate::types::WorkItemState::Open {
            if matches!(
                scenario,
                scheduler::CanonicalActivationScenario::ExactTaskRejoin { .. }
            ) && task.is_some_and(|task| {
                crate::runtime::task_state_reducer::is_terminal_task_status(&task.status)
            }) {
                return Ok(CanonicalClaimOutcome::ReduceOnly);
            }
            return Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason: "canonical_work_item_not_open_same_agent",
            });
        }
        if let scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation {
            expected_work_item_revision,
            ..
        } = &scenario
        {
            if work_item.revision != *expected_work_item_revision {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_autonomous_work_item_revision_stale",
                });
            }
        }
        let Some(work_projection) =
            captured_work.scheduler_work_projection(state, triggers, &work_item.id)?
        else {
            return Ok(canonical_claim_hard_blocker(
                scenario_class,
                "canonical_work_item_projection_missing",
            ));
        };
        observation.work_item_scheduling_revision = Some(work_projection.revision);
        observation.work_item_scheduling_state = Some(work_projection.scheduling_state);
        observation.work_item_scheduling_reason = Some(work_projection.reason_code);
        observation.active_wait_ids = work_projection
            .active_wait_conditions
            .iter()
            .map(|wait| wait.id.clone())
            .collect();
        if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
        ) {
            if !crate::runtime::turn::TurnModelSelection::message_has_valid_provider_recovery(
                message,
            ) {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_directive_invalid",
                });
            }
            // A runnable projection alone cannot authorize replaying an exact wait.
            let exact_authority = self.provider_recovery_exact_wait_authority(
                message,
                existing_execution.as_ref(),
                &work_item,
                inputs,
            )?;
            let recoverable_projection = matches!(
                work_projection.scheduling_state,
                crate::types::WorkItemSchedulingState::Runnable
                    | crate::types::WorkItemSchedulingState::WaitingOperator
                    | crate::types::WorkItemSchedulingState::WaitingTask
                    | crate::types::WorkItemSchedulingState::WaitingExternal
                    | crate::types::WorkItemSchedulingState::WaitingTimer
                    | crate::types::WorkItemSchedulingState::WaitingSystem
            ) || (work_projection.scheduling_state
                == crate::types::WorkItemSchedulingState::Blocked
                && exact_authority == Some(true));
            if exact_authority == Some(false) || !recoverable_projection {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_work_item_not_recoverable",
                });
            }
        }
        if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation { .. }
                | scheduler::CanonicalActivationScenario::InternalFollowup { .. }
        ) && work_projection.scheduling_state != crate::types::WorkItemSchedulingState::Runnable
        {
            use crate::types::WorkItemSchedulingState as Scheduling;
            if matches!(
                scenario,
                scheduler::CanonicalActivationScenario::InternalFollowup { .. }
            ) && matches!(
                work_projection.scheduling_state,
                Scheduling::WaitingOperator
                    | Scheduling::WaitingTask
                    | Scheduling::WaitingExternal
                    | Scheduling::WaitingTimer
                    | Scheduling::WaitingSystem
                    | Scheduling::Blocked
            ) && self.is_waiting_agent_reply(message, captured_tasks, work_item_id)?
            {
                return Ok(CanonicalClaimOutcome::WaitForReplyOwner);
            }
            return Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason: match scenario {
                    scheduler::CanonicalActivationScenario::InternalFollowup { .. } => {
                        "canonical_internal_followup_work_item_not_runnable"
                    }
                    _ => "canonical_autonomous_work_item_not_runnable",
                },
            });
        }

        let authoritative_work = existing_execution
            .as_ref()
            .and_then(|state| state.work_items.get(work_item_id));
        let interrupted_task_result_attempt = if let Some((_, attempt)) = interrupted_exact_wait {
            Some(attempt)
        } else if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ExactTaskRejoin { .. }
        ) {
            existing_execution.as_ref().and_then(|state| {
                let matching = state
                    .attempts
                    .values()
                    .filter(|attempt| {
                        attempt.state
                            == crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
                            && execution_attempt_matches_scenario(attempt, message, &scenario)
                    })
                    .collect::<Vec<_>>();
                let [attempt] = matching.as_slice() else {
                    return None;
                };
                Some((*attempt).clone())
            })
        } else {
            None
        };
        let interrupted_task_result_replay = interrupted_task_result_attempt.is_some()
            && authoritative_work.is_some_and(|record| match (&record.state, &scenario) {
                (
                    crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                        wait, ..
                    },
                    scheduler::CanonicalActivationScenario::ExactTaskRejoin {
                        wait_id: Some(wait_id),
                        ..
                    }
                    | scheduler::CanonicalActivationScenario::ExactWaitResume { wait_id, .. },
                ) => &wait.wait_id == wait_id,
                (
                    crate::domain::execution_protocol::WorkItemExecutionState::Runnable {
                        recovery_ref: Some(recovery_ref),
                        ..
                    },
                    _,
                ) => recovery_ref == "interrupted",
                _ => false,
            });
        if let scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation {
            expected_work_item_revision,
            expected_work_item_generation,
            ..
        } = &scenario
        {
            let Some(authoritative_work) = authoritative_work else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_autonomous_execution_authority_missing",
                });
            };
            if authoritative_work.source_revision != *expected_work_item_revision {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_autonomous_execution_revision_stale",
                });
            }
            if expected_work_item_generation
                .is_some_and(|generation| authoritative_work.generation() != generation)
            {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_autonomous_execution_generation_stale",
                });
            }
        }
        let recovery_of_attempt_id = if interrupted_task_result_replay {
            interrupted_task_result_attempt.map(|attempt| attempt.attempt_id)
        } else if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
        ) {
            let Some(attempt_id) = self.provider_recovery_source_attempt_id(
                message,
                existing_execution.as_ref(),
                inputs,
            )?
            else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_source_invalid",
                });
            };
            Some(attempt_id)
        } else {
            None
        };
        if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
        ) {
            let Some(authoritative_work) = authoritative_work else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_execution_authority_missing",
                });
            };
            if !matches!(
                authoritative_work.state,
                crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
                    | crate::domain::execution_protocol::WorkItemExecutionState::Waiting { .. }
            ) {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_execution_not_recoverable",
                });
            }
        }
        let wait_id = match &scenario {
            scheduler::CanonicalActivationScenario::ExactTaskRejoin { wait_id, .. }
            | scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                wait_id,
                ..
            } => wait_id.as_deref(),
            scheduler::CanonicalActivationScenario::ExactWaitResume { wait_id, .. } => {
                Some(wait_id.as_str())
            }
            scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation { .. }
            | scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
            | scheduler::CanonicalActivationScenario::InternalFollowup { .. } => None,
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. } => {
                unreachable!("lifecycle scenario is planned before WorkItem lookup")
            }
            scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. } => {
                unreachable!("provider recovery lifecycle is planned before WorkItem lookup")
            }
        };
        if let Some(wait_id) = wait_id {
            // A matching durable wait authorizes this continuation, not
            // ordinary WorkItem work. Business blockers survive settlement;
            // stop, owner closure and wait replacement remain fenced.
            let Some(authoritative_work) = authoritative_work else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_wait_execution_authority_missing",
                });
            };
            // A registration that ran while no attempt was in flight leaves
            // the canonical record Runnable: the durable wait is still the
            // authority for this resume. Revision consistency is independently
            // checked by the claim transaction.
            // Other states keep the strict Waiting fence.
            let durable_wait_authorizes_runnable = matches!(
                &authoritative_work.state,
                crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
            );
            if !matches!(
                &authoritative_work.state,
                crate::domain::execution_protocol::WorkItemExecutionState::Waiting { wait, .. }
                    if wait.wait_id == wait_id
            ) && !interrupted_task_result_replay
                && !durable_wait_authorizes_runnable
            {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_wait_execution_authority_mismatch",
                });
            }
        } else if !matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
        ) && !interrupted_task_result_replay
            && authoritative_work.is_some_and(|record| {
                !matches!(
                    record.state,
                    crate::domain::execution_protocol::WorkItemExecutionState::Runnable { .. }
                )
            })
        {
            // A temporarily non-runnable canonical execution is a state of
            // the lane, not a defect of the input (#3773). A validated task
            // result settles reducer-only so its pending settlement survives
            // for the next legal activation; other validated runtime inputs
            // defer in place instead of being dropped or escalated to
            // quarantine by poll count alone.
            return Ok(if message.kind == MessageKind::TaskResult {
                CanonicalClaimOutcome::ReduceOnly
            } else {
                CanonicalClaimOutcome::DeferUntilRunnable {
                    scenario_class,
                    reason: "canonical_work_item_execution_not_runnable",
                }
            });
        }

        let scheduling_generation =
            authoritative_work.map_or(work_item.revision.max(1), |record| record.generation());
        let activation_id = inputs.next_execution_attempt_id(&message.id)?;
        if let Some(existing_attempt) = existing_execution
            .as_ref()
            .and_then(|state| state.attempts.get(&activation_id))
        {
            if execution_attempt_matches_scenario(existing_attempt, message, &scenario)
                && (!matches!(
                    scenario,
                    scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
                ) || existing_attempt.recovery_of_attempt_id == recovery_of_attempt_id)
            {
                return Ok(CanonicalClaimOutcome::Plan(CanonicalClaimPlan {
                    activation_id,
                    scenario_class,
                    work_item_id: Some(work_item.id.clone()),
                    work_item_expectation: Some(
                        crate::runtime_db::transitions::SchedulerClaimWorkItemExpectation::Snapshot(
                            work_item.clone(),
                        ),
                    ),
                    execution_protocol:
                        crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
                }));
            }
            return Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason: "canonical_execution_attempt_replay_conflict",
            });
        }
        let execution_protocol = self.plan_execution_protocol_claim_from_captured(
            inputs,
            captured_tasks,
            message,
            &scenario,
            &activation_id,
            Some((&work_item, scheduling_generation)),
            wait_id,
            recovery_of_attempt_id,
        )?;
        let work_item_expectation = match scenario {
            scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation { .. }
            | scheduler::CanonicalActivationScenario::InternalFollowup { .. } => Some(
                crate::runtime_db::transitions::SchedulerClaimWorkItemExpectation::Runnable(
                    work_item.clone(),
                ),
            ),
            _ => Some(
                crate::runtime_db::transitions::SchedulerClaimWorkItemExpectation::Snapshot(
                    work_item.clone(),
                ),
            ),
        };

        Ok(CanonicalClaimOutcome::Plan(CanonicalClaimPlan {
            activation_id,
            scenario_class,
            work_item_id: Some(work_item.id),
            work_item_expectation,
            execution_protocol,
        }))
    }

    fn interrupted_exact_wait_recovery(
        &self,
        message: &MessageEnvelope,
        execution: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
        tasks: &super::resident_task::CapturedTasks,
        work: &super::resident_work::CapturedWork,
    ) -> Result<
        Option<(
            scheduler::CanonicalActivationScenario,
            crate::domain::execution_protocol::ExecutionAttempt,
        )>,
    > {
        use crate::domain::execution_protocol::{
            ExecutionAttemptState, ExecutionSourceIdentity, WorkItemExecutionState,
        };

        let Some(execution) = execution else {
            return Ok(None);
        };
        let repaired_wait = super::task_reads::exact_waiter_recovery_replay_wait(
            message,
            tasks,
            work,
            self.runtime.now(),
        )?;
        let external = work
            .waits_triggered_by(&message.id)?
            .into_iter()
            .filter(|wait| {
                wait.agent_id == message.agent_id
                    && wait.work_item_id.is_some()
                    && wait.kind == crate::types::WaitConditionKind::External
                    && wait.source.as_deref() == Some("WaitFor")
                    && wait.status == WaitConditionStatus::Resolved
                    && wait.cancelled_at.is_none()
                    && message.source_refs.get("wait_id") == Some(&wait.id)
                    && scheduler::message_matches_wait_condition(message, wait)
            })
            .collect::<Vec<_>>();
        let external = match external.as_slice() {
            [wait] => Some(*wait),
            _ => None,
        };
        let parked = self
            .runtime
            .inner
            .runtime_db
            .provider_queue_parking(&message.agent_id, &message.id)?
            .is_some();
        let ordinary_external = external.is_some() && !parked;
        let repaired_wait = repaired_wait.or(external.filter(|_| !parked));
        if repaired_wait.is_none() && !parked {
            return Ok(None);
        }
        let parked_waits = if repaired_wait.is_none() {
            work.waits_triggered_by(&message.id)?
                .into_iter()
                .filter(|wait| {
                    wait.agent_id == message.agent_id
                        && wait.source.as_deref() == Some("WaitFor")
                        && wait.status == WaitConditionStatus::Resolved
                        && wait.cancelled_at.is_none()
                        && wait
                            .expires_at
                            .is_none_or(|until| until > self.runtime.now())
                        && scheduler::message_matches_wait_condition(message, wait)
                })
                .map(|wait| {
                    self.runtime
                        .inner
                        .runtime_db
                        .provider_parked_wait_replay_is_current(
                            &message.agent_id,
                            &message.id,
                            &wait.id,
                        )
                        .map(|current| current.then_some(wait))
                })
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let wait = match (repaired_wait, parked_waits.as_slice()) {
            (Some(wait), _) => wait,
            (None, [wait]) => *wait,
            _ => return Ok(None),
        };
        if wait.trigger_message_id() != Some(message.id.as_str()) {
            return Ok(None);
        }
        let owner = if let Some(work_item_id) = &wait.work_item_id {
            crate::domain::scheduler::SchedulerOwner::WorkItem {
                work_item_id: work_item_id.clone(),
            }
        } else {
            crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
                agent_id: message.agent_id.clone(),
            }
        };
        let scenario = scheduler::CanonicalActivationScenario::ExactWaitResume {
            owner,
            wait_id: wait.id.clone(),
        };
        let expected_source = ExecutionSourceIdentity::TriggeredWait {
            wait_id: wait.id.clone(),
            trigger_message_id: message.id.clone(),
            ingress: execution_wait_ingress(message),
        };
        // Resolved waits stay terminal. Only their interrupted canonical leaf
        // can replay the same immutable source, never a replacement wait.
        let matching = execution
            .attempts
            .values()
            .filter(|attempt| {
                attempt.state == ExecutionAttemptState::Interrupted
                    && attempt.source.identity == expected_source
                    && message.message_seq == Some(attempt.source.generation)
                    && attempt.admitted_fences.source_revision == attempt.source.generation
                    && wait.work_item_id.as_ref().is_none_or(|work_item_id| {
                        execution
                            .work_items
                            .get(work_item_id)
                            .is_some_and(|record| {
                                match &record.state {
                                    WorkItemExecutionState::Waiting {
                                        generation,
                                        wait: retained,
                                    } => {
                                        retained.wait_id == wait.id
                                            && attempt
                                                .admitted_fences
                                                .work_item_generation
                                                .and_then(|previous| previous.checked_add(1))
                                                == Some(*generation)
                                    }
                                    // Attempts interrupted before the state migration may
                                    // still have the legacy Runnable replay marker.
                                    WorkItemExecutionState::Runnable {
                                        recovery_ref: Some(recovery_ref),
                                        ..
                                    } => recovery_ref == "interrupted",
                                    _ => false,
                                }
                            })
                    })
                    && canonical_lifecycle_attempt_lineage_is_valid(
                        execution,
                        message,
                        &scenario,
                        &attempt.attempt_id,
                    )
                    && !execution.attempts.values().any(|successor| {
                        successor.recovery_of_attempt_id.as_deref()
                            == Some(attempt.attempt_id.as_str())
                    })
            })
            .collect::<Vec<_>>();
        let [attempt] = matching.as_slice() else {
            return Ok(None);
        };
        if ordinary_external {
            use crate::domain::execution_protocol as ep;
            let outcome = attempt
                .terminal_outcome_id
                .as_ref()
                .and_then(|id| execution.outcomes.get(id));
            // Queue priority is settled before admission. A prompt bound to this
            // waiting owner cannot run until its interrupted trigger resumes.
            if attempt.recovery_of_attempt_id.is_some()
                || !matches!(outcome.map(|record| &record.outcome),
                    Some(ep::ExecutionOutcome::Turn(ep::TurnSettlement {
                        outcome: ep::TurnOutcome::Interrupted { interruption: ep::TurnInterruption::Interrupted { reason } },
                        work_item_effect: Some(ep::TurnWorkItemEffect::ResumeInterrupted)
                    })) if matches!(reason.as_str(), "runtime_interrupted" | "startup_recovery/daemon_restart")
                )
            {
                return Ok(None);
            }
        }
        Ok(Some((scenario, (*attempt).clone())))
    }

    fn plan_canonical_lifecycle_activation_claim(
        &self,
        message: &MessageEnvelope,
        scenario: scheduler::CanonicalActivationScenario,
        existing_execution: Option<crate::domain::execution_protocol::ExecutionProtocolState>,
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        interrupted_exact_attempt: Option<crate::domain::execution_protocol::ExecutionAttempt>,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
        work: &super::resident_work::CapturedWork,
        captured_tasks: &super::resident_task::CapturedTasks,
    ) -> Result<CanonicalClaimOutcome> {
        let repaired_wait = matches!(
            &message.origin,
            MessageOrigin::System { subsystem } if subsystem == "task_result_recovery"
        )
        .then(|| super::task_reads::exact_waiter_recovery_wait(message, captured_tasks, work))
        .transpose()?
        .flatten();
        let wait_id = match &scenario {
            scheduler::CanonicalActivationScenario::ExactWaitResume { owner, wait_id }
                if owner
                    == &(crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
                        agent_id: message.agent_id.clone(),
                    }) =>
            {
                let matching =
                    work.waits_triggered_by(&message.id)?
                        .into_iter()
                        .find(|condition| {
                            condition.id == *wait_id
                                && condition.work_item_id.is_none()
                                && matches!(
                                    condition.status,
                                    crate::types::WaitConditionStatus::Triggered
                                        | crate::types::WaitConditionStatus::Resolved
                                )
                                && condition.trigger_message_id() == Some(message.id.as_str())
                                && (scheduler::message_matches_wait_condition(message, condition)
                                    || repaired_wait
                                        .as_ref()
                                        .is_some_and(|wait| wait.id == condition.id))
                        });
                if matching.is_none() {
                    return Ok(CanonicalClaimOutcome::RejectQueued {
                        scenario_class,
                        reason: "canonical_lifecycle_wait_stale",
                    });
                }
                Some(wait_id.as_str())
            }
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge { agent_id }
            | scheduler::CanonicalActivationScenario::UnboundProviderRecovery { agent_id }
                if agent_id == &message.agent_id =>
            {
                None
            }
            _ => {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_lifecycle_binding_mismatch",
                });
            }
        };
        let provider_source = if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. }
        ) {
            let resolved = existing_execution
                .as_ref()
                .map(|state| {
                    match super::provider_recovery::resolve_from_captured(inputs, message, state) {
                        Ok(source) => Ok(Some(source)),
                        Err(error) if super::provider_recovery::is_preparation_error(&error) => {
                            Err(error)
                        }
                        Err(_) => Ok(None),
                    }
                })
                .transpose()?
                .flatten();
            let Some(source) = resolved else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_source_invalid",
                });
            };
            Some(source)
        } else {
            None
        };
        let activation_id = inputs.next_execution_attempt_id(&message.id)?;
        if let Some(existing_attempt) = existing_execution
            .as_ref()
            .and_then(|state| state.attempts.get(&activation_id))
        {
            if execution_attempt_matches_scenario(existing_attempt, message, &scenario)
                && provider_source.as_ref().is_none_or(|source| {
                    existing_attempt
                        .binding
                        .matches_in_agent(&source.predecessor.binding, &message.agent_id)
                        && existing_attempt.recovery_of_attempt_id.as_deref()
                            == Some(source.predecessor.attempt_id.as_str())
                })
            {
                return Ok(CanonicalClaimOutcome::Plan(CanonicalClaimPlan {
                    activation_id,
                    scenario_class,
                    work_item_id: None,
                    work_item_expectation: None,
                    execution_protocol:
                        crate::runtime_db::transitions::ExecutionProtocolTransition::default(),
                }));
            }
            return Ok(CanonicalClaimOutcome::RejectQueued {
                scenario_class,
                reason: "canonical_execution_attempt_replay_conflict",
            });
        }
        let recovery_of_attempt_id = if provider_source.is_some() {
            let Some(predecessor) = self.provider_recovery_source_attempt_id(
                message,
                existing_execution.as_ref(),
                inputs,
            )?
            else {
                return Ok(CanonicalClaimOutcome::RejectQueued {
                    scenario_class,
                    reason: "canonical_provider_recovery_replay_exhausted",
                });
            };
            Some(predecessor)
        } else if let Some(attempt) = interrupted_exact_attempt {
            Some(attempt.attempt_id)
        } else {
            match self.canonical_lifecycle_recovery(
                message,
                &scenario,
                existing_execution.as_ref(),
                inputs,
            )? {
                CanonicalLifecycleRecovery::None => None,
                CanonicalLifecycleRecovery::RecoverFrom(attempt_id) => Some(attempt_id),
                CanonicalLifecycleRecovery::Invalid => {
                    return Ok(CanonicalClaimOutcome::RejectQueued {
                        scenario_class,
                        reason: "canonical_lifecycle_recovery_source_invalid",
                    });
                }
            }
        };
        let execution_protocol = self.plan_execution_protocol_claim_from_captured(
            inputs,
            captured_tasks,
            message,
            &scenario,
            &activation_id,
            None,
            wait_id,
            recovery_of_attempt_id,
        )?;
        Ok(CanonicalClaimOutcome::Plan(CanonicalClaimPlan {
            activation_id,
            scenario_class,
            work_item_id: None,
            work_item_expectation: None,
            execution_protocol,
        }))
    }

    fn canonical_lifecycle_recovery(
        &self,
        message: &MessageEnvelope,
        scenario: &scheduler::CanonicalActivationScenario,
        existing_execution: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
    ) -> Result<CanonicalLifecycleRecovery> {
        let Some(delivery) = self
            .runtime
            .inner
            .runtime_db
            .agent_message_deliveries()
            .latest_for_message_preparation(&message.id)?
        else {
            return Ok(CanonicalLifecycleRecovery::None);
        };
        let Some(predecessor_id) = delivery.activation_id.as_deref() else {
            return Ok(CanonicalLifecycleRecovery::None);
        };
        if delivery.target_agent_id != message.agent_id
            || delivery.message_id.as_deref() != Some(message.id.as_str())
        {
            return Ok(CanonicalLifecycleRecovery::Invalid);
        }
        // A complete source index proves an asserted ID never belonged to
        // this input. A known/pruned member still requires its exact body.
        let source = inputs.execution.source(&message.id)?;
        let Some(observation) = source.attempts.get(predecessor_id) else {
            return Ok(CanonicalLifecycleRecovery::Invalid);
        };
        let key = super::resident_input_evidence::InputEvidenceKey::new(
            super::resident_input_evidence::InputEvidenceFamily::Attempt,
            predecessor_id,
        );
        if observation.pruned || inputs.lookup(&key)?.is_none() {
            return Err(
                super::resident_input_evidence::InputEvidenceReadError::NeedsPreparation(key)
                    .into(),
            );
        }
        let Some(predecessor) =
            existing_execution.and_then(|state| state.attempts.get(predecessor_id))
        else {
            return Ok(CanonicalLifecycleRecovery::Invalid);
        };
        if predecessor.state
            != crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
            || !existing_execution.is_some_and(|state| {
                canonical_lifecycle_attempt_lineage_is_valid(
                    state,
                    message,
                    scenario,
                    predecessor_id,
                )
            })
        {
            return Ok(CanonicalLifecycleRecovery::Invalid);
        }
        Ok(CanonicalLifecycleRecovery::RecoverFrom(
            predecessor_id.to_owned(),
        ))
    }

    #[inline(never)]
    fn consume_settled_recovery_source<'b>(
        &'b self,
        candidate: &'b QueueCandidate,
        message: &'b MessageEnvelope,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PrepareMessageOutcome>> + Send + 'b>,
    > {
        Box::pin(self.consume_settled_recovery_source_inner(candidate, message))
    }

    async fn consume_settled_recovery_source_inner(
        &self,
        candidate: &QueueCandidate,
        message: &MessageEnvelope,
    ) -> Result<PrepareMessageOutcome> {
        let mut guard = self.runtime.begin_mutation().await?;
        if self.runtime.inner.shutdown_requested.load(Ordering::SeqCst) {
            drop(guard);
            return Ok(PrepareMessageOutcome::Poll(self.shutdown().await?));
        }
        if guard.state.status == AgentStatus::Stopped {
            return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Stopped(
                guard.state.clone(),
                guard.queue.len(),
            )));
        }
        if !self
            .queue_candidate_is_selected(&mut guard, candidate)
            .await?
        {
            return Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Idle));
        }
        let expected = self
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest_for_preparation(&message.id)?
            .ok_or_else(|| anyhow!("settled recovery source has no durable queue entry"))?;
        if !matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            return Ok(PrepareMessageOutcome::Replan);
        }
        let mut record = expected.clone();
        record.status = QueueEntryStatus::Processed;
        record.updated_at = self.runtime.now();
        let mut next_state = guard.state.clone();
        next_state.pending = guard.queue.len().saturating_sub(1);
        let decision = scheduler::SchedulerDecision::new(
            scheduler::SchedulerDecisionKind::ReduceMessageOnly,
            "task_result_recovery_already_settled",
        )
        .message(message)
        .boundary(scheduler::SchedulerBoundary::RunLoop.as_str())
        .model_reentry(false);
        let mut audit_events =
            scheduler::scheduler_decision_events(&message.agent_id, &decision)?.to_vec();
        audit_events.push(AuditEvent::legacy(
            "task_result_recovery_source_consumed",
            serde_json::json!({
                "message_id": message.id,
                "agent_id": message.agent_id,
                "work_item_id": message.work_item_id,
                "result_message_id": message.source_refs.get("task_result_message_id"),
                "result_identity": message.source_refs.get("task_result_identity"),
                "owner_key": message.source_refs.get("task_result_owner_key"),
                "prior_queue_status": expected.status,
                "queue_status": record.status,
                "reason": "owner_results_already_settled",
                "disposition": "system_only",
            }),
        ));
        let command = crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id: message.agent_id.clone(),
            operation: crate::runtime_db::transitions::QueueOperation::Settle,
            mutation:
                crate::runtime_db::transitions::QueueMutation::ConsumeSettledTaskResultRecovery {
                    expected,
                    record,
                    source: Box::new(message.clone()),
                },
            scheduler_claim_work_item: None,
            agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(guard.state.clone())),
                record: Box::new(next_state.clone()),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events,
            notify_scheduler: true,
            fault: self.runtime.take_transition_fault(),
            brief_evidence: Vec::new(),
        };
        let commit = guard
            .commit_prepared_queue(
                crate::ids::audit_event_id(),
                crate::runtime_db::transitions::PreparedQueueTransition::new(command),
            )
            .await?;
        if !commit.applied {
            return Ok(PrepareMessageOutcome::Replan);
        }
        drop(guard);
        self.runtime.apply_transition_commit(commit).await;
        Ok(PrepareMessageOutcome::Poll(RunLoopPoll::Idle))
    }

    fn planner_preparation_roots(
        &self,
        message: &MessageEnvelope,
    ) -> Result<std::collections::BTreeSet<super::resident_input_evidence::InputEvidenceKey>> {
        use super::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        let mut roots = std::collections::BTreeSet::from([Key::new(Family::Message, &message.id)]);
        if let Some(work) = &message.work_item_id {
            roots.insert(Key::new(Family::WorkExecution, work));
        }
        // Snapshot preparation validates asserted recovery sources on its
        // same read view, including focused canonical absence observations.
        // The exact incoming source index already includes all Interrupted
        // predecessor bodies. An asserted delivery ID is authority to validate,
        // not permission to turn a nonexistent Attempt into preparation debt.
        Ok(roots)
    }

    #[inline(never)]
    fn interrupt_unclaimed_context_preparation<'b>(
        &'b self,
        candidate: &'b QueueCandidate,
        message: &'b MessageEnvelope,
        error: &'b anyhow::Error,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'b>> {
        Box::pin(self.interrupt_unclaimed_context_preparation_inner(candidate, message, error))
    }

    async fn interrupt_unclaimed_context_preparation_inner(
        &self,
        candidate: &QueueCandidate,
        message: &MessageEnvelope,
        error: &anyhow::Error,
    ) -> Result<bool> {
        // Settlement is a storage write: transient SQLITE_BUSY must not
        // immediately abort the queue entry. Retry the whole settlement
        // attempt with the same bounded exponential backoff as the
        // task-preparation commit loop; exhaustion keeps the aborted
        // terminal error path and its audit fields.
        let mut busy_retry = crate::runtime_error::StorageBusyRetry::new();
        loop {
            match self
                .interrupt_unclaimed_context_preparation_once(candidate, message, error)
                .await
            {
                Ok(applied) => return Ok(applied),
                Err(settlement_error) => {
                    if !busy_retry.record_attempt_and_should_retry(&settlement_error) {
                        return Err(settlement_error);
                    }
                    let backoff = busy_retry.next_backoff();
                    tracing::trace!(
                        target: "holon::performance",
                        attempts = busy_retry.attempts(),
                        retry_delay_ms = backoff.as_millis() as u64,
                        "context preparation settlement storage busy; retrying after backoff"
                    );
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    async fn interrupt_unclaimed_context_preparation_once(
        &self,
        candidate: &QueueCandidate,
        message: &MessageEnvelope,
        error: &anyhow::Error,
    ) -> Result<bool> {
        let expected = self
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest_for_preparation(&message.id)?
            .ok_or_else(|| anyhow!("context preparation queue entry is missing"))?;
        if !matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            return Ok(false);
        }
        let (status, reason) = super::runtime_error_queue_settlement(
            &message.kind,
            super::runtime_generated_recovery_input(message),
            error,
        );
        let mut interrupted = expected.clone();
        interrupted.status = status.clone();
        interrupted.updated_at = self.runtime.now();
        let mut guard = self.runtime.begin_mutation().await?;
        if !self
            .queue_candidate_is_selected(&mut guard, candidate)
            .await?
        {
            return Ok(false);
        }
        // No claim or Start was committed. Preserve the accepted source and its
        // pending count; a later runtime rebuild may retry this Interrupted row.
        let descriptor = crate::runtime_error::describe_runtime_error(error);
        let command = crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id: message.agent_id.clone(),
            operation: crate::runtime_db::transitions::QueueOperation::Settle,
            mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                expected,
                record: interrupted,
            },
            scheduler_claim_work_item: None,
            agent_state: None,
            message_evidence: vec![message.clone()],
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![
                AuditEvent::legacy(
                    "runtime_error",
                    serde_json::json!({
                        "message_id": message.id,
                        "message_kind": message.kind,
                        "domain": descriptor.domain,
                        "code": descriptor.code,
                        "retryable": descriptor.retryable,
                        "error": descriptor.operator_message,
                        "recovery_hint": descriptor.recovery_hint,
                        "safe_context": descriptor.safe_context,
                        "source_chain": descriptor.source_chain,
                    }),
                ),
                AuditEvent::legacy(
                    "queue_entry_settled",
                    serde_json::json!({
                        "message_id": message.id,
                        "message_kind": message.kind,
                        "status": status,
                        "reason": reason,
                    }),
                ),
            ],
            notify_scheduler: false,
            fault: self.runtime.take_transition_fault(),
            brief_evidence: Vec::new(),
        };
        let operation_id = command.audit_events[0].id.clone();
        let commit = guard
            .commit_prepared_queue(
                operation_id,
                crate::runtime_db::transitions::PreparedQueueTransition::new(command),
            )
            .await?;
        let applied = commit.applied;
        drop(guard);
        self.runtime.apply_transition_commit(commit).await;
        Ok(applied)
    }

    #[inline(never)]
    fn terminalize_rejected_queue_head<'b>(
        &'b self,
        candidate: &'b QueueCandidate,
        message: &'b MessageEnvelope,
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
        observation: &'b CanonicalClaimObservation,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<bool>> + Send + 'b>> {
        Box::pin(self.terminalize_rejected_queue_head_inner(
            candidate,
            message,
            scenario_class,
            reason,
            observation,
        ))
    }

    async fn terminalize_rejected_queue_head_inner(
        &self,
        candidate: &QueueCandidate,
        message: &MessageEnvelope,
        scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
        reason: &'static str,
        observation: &CanonicalClaimObservation,
    ) -> Result<bool> {
        let expected = self
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest_for_preparation(&message.id)?
            .ok_or_else(|| anyhow!("rejected queue entry is missing durable state"))?;
        if !matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            return Ok(false);
        }
        let mut dropped = expected.clone();
        dropped.status = QueueEntryStatus::Dropped;
        dropped.updated_at = self.runtime.now();
        let mut guard = self.runtime.begin_mutation().await?;
        let inputs = {
            use crate::{
                runtime::versioned_domain::ScopeLiveness,
                runtime_db::{
                    cached_scoped_evidence_reader::CachedScopedEvidenceReader,
                    context_inputs::ContextDurableRead,
                    input_evidence_snapshot::{
                        prepare_narrow_scheduler_inputs_tx, InputEvidenceLoadRequest,
                    },
                },
            };
            let root = guard.capture_published_root()?;
            let scope = guard.input_evidence_scope();
            let (mut roots, record_limit, byte_limit) = guard.context_input_evidence_policy()?;
            roots.extend(self.planner_preparation_roots(message)?);
            roots.insert(resident_input_evidence::InputEvidenceKey::new(
                resident_input_evidence::InputEvidenceFamily::Message,
                &message.id,
            ));
            let request = InputEvidenceLoadRequest {
                query: None,
                windows: Vec::new(),
                mandatory_roots: roots,
                interrupted_sources: std::collections::BTreeSet::from([message.id.clone()]),
                selected_completion_brief_ids: Default::default(),
                record_limit,
                byte_limit,
            };
            let inputs = self
                .runtime
                .inner
                .runtime_db
                .read_for_preparation_labelled(
                    "scheduler.terminalize_rejected_queue_head",
                    |tx| {
                        let scope_read =
                            ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                        anyhow::ensure!(
                            scope_read.facts().state.as_deref() == Some(root.state.as_ref())
                                && scope_read.facts().control_revision.is_some(),
                            "rejected queue head canonical State differs from published root"
                        );
                        let _fenced = CachedScopedEvidenceReader::new(
                            tx,
                            scope.clone(),
                            &scope_read,
                            ScopeLiveness::ActiveOnly,
                            scope_read.facts().control_revision,
                        )?;
                        prepare_narrow_scheduler_inputs_tx(
                            tx,
                            &scope,
                            &request,
                            &scope_read,
                            &self.runtime.inner.input_evidence_budget,
                        )
                    },
                )?;
            let current = guard.capture_published_root()?;
            anyhow::ensure!(
                current.token == root.token && current.state == root.state,
                "rejected queue head publication changed during source inspection"
            );
            inputs
        };
        let recovery_failure =
            if crate::runtime::turn::TurnModelSelection::message_has_provider_recovery_provenance(
                message,
            ) {
                let detail = if reason == "canonical_provider_recovery_source_invalid" {
                    let Some(detail) =
                        super::provider_recovery::invalid_source_reason_from_captured(
                            &inputs, message,
                        )?
                    else {
                        return Ok(false);
                    };
                    detail
                } else {
                    match inputs.execution_state_if_initialized()? {
                        Some(state) => match super::provider_recovery::resolve_from_captured(
                            &inputs, message, &state,
                        ) {
                            Ok(_) => reason.to_string(),
                            Err(error)
                                if super::provider_recovery::is_preparation_error(&error) =>
                            {
                                return Err(error);
                            }
                            Err(error) => error.to_string(),
                        },
                        None => reason.to_string(),
                    }
                };
                Some(crate::types::BriefRecord::new(
                    &message.agent_id,
                    crate::types::BriefKind::Failure,
                    format!(
                        "Provider recovery rejected; no model request or unrelated focused task was executed. Reason: {detail}. source turn={}, source message={}.",
                        message
                            .source_refs
                            .get("source_turn_id")
                            .map(String::as_str)
                            .unwrap_or("missing"),
                        message
                            .source_refs
                            .get("source_message_id")
                            .map(String::as_str)
                            .unwrap_or("missing"),
                    ),
                    Some(message.id.clone()),
                    None,
                ))
            } else {
                None
            };
        let scenario_variant = observation
            .scenario
            .as_ref()
            .map(|scenario| match scenario {
                scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. } => {
                    "UnboundProviderRecovery"
                }
                scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation {
                    ..
                } => "WorkItemAutonomousContinuation",
                scheduler::CanonicalActivationScenario::ProviderRecovery { .. } => {
                    "ProviderRecovery"
                }
                scheduler::CanonicalActivationScenario::InternalFollowup { .. } => {
                    "InternalFollowup"
                }
                scheduler::CanonicalActivationScenario::ExactTaskRejoin { .. } => "ExactTaskRejoin",
                scheduler::CanonicalActivationScenario::ExactWaitResume { .. } => "ExactWaitResume",
                scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. } => {
                    "LifecycleExternalNudge"
                }
                scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput { .. } => {
                    "ExplicitlyBoundOperatorInput"
                }
            });
        let work_item_id = observation
            .scenario
            .as_ref()
            .and_then(scheduler::CanonicalActivationScenario::work_item_id);
        let scenario_wait_id = observation
            .scenario
            .as_ref()
            .and_then(|scenario| match scenario {
                scheduler::CanonicalActivationScenario::ExactWaitResume { wait_id, .. } => {
                    Some(wait_id.as_str())
                }
                scheduler::CanonicalActivationScenario::ExactTaskRejoin { wait_id, .. }
                | scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                    wait_id,
                    ..
                } => wait_id.as_deref(),
                _ => None,
            });
        let canonical_execution_owner = observation
            .canonical_execution
            .as_ref()
            .and(work_item_id)
            .map(|work_item_id| {
                serde_json::json!({
                    "agent_id": message.agent_id,
                    "work_item_id": work_item_id,
                })
            });
        // These are the planner's independent read snapshots, not additional
        // commit fences; queue/state CAS below remains the settlement authority.
        let rejection_observation = serde_json::json!({
            "source": "canonical_activation_plan",
            "commit_authority": false,
            "candidate": observation.candidate.as_ref().map(|candidate| format!("{candidate:?}")),
            "scenario_variant": scenario_variant,
            "work_item_id": work_item_id,
            "work_item_revision": observation.work_item_revision,
            "work_item_scheduling_revision": observation.work_item_scheduling_revision,
            "work_item_scheduling_state": observation.work_item_scheduling_state,
            "work_item_scheduling_reason": observation.work_item_scheduling_reason,
            "active_wait_ids": observation.active_wait_ids,
            "scenario_wait_id": scenario_wait_id,
            "canonical_execution_owner": canonical_execution_owner,
            "canonical_execution": observation.canonical_execution,
        });
        let invariant_event = scheduler::scheduler_invariant_diagnostic_event(
            &message.agent_id,
            reason,
            "run_loop",
            message.work_item_id.clone(),
            Some(message.id.clone()),
            vec![
                format!("message_kind={:?}", message.kind),
                format!("message_origin={:?}", message.origin),
                format!("authority_class={:?}", message.authority_class),
                format!("delivery_surface={:?}", message.delivery_surface),
                format!("admission_context={:?}", message.admission_context),
                format!("scenario_class={}", scenario_class.as_str()),
                format!("rejection_observation={rejection_observation}"),
                "queue_disposition=dropped".into(),
            ],
        )?;
        if !self
            .queue_candidate_is_selected(&mut guard, candidate)
            .await?
        {
            return Ok(false);
        }
        let mut next_state = guard.state.clone();
        next_state.pending = guard.queue.len().saturating_sub(1);
        let command = crate::runtime_db::transitions::QueueTransitionCommand {
            agent_id: message.agent_id.clone(),
            operation: crate::runtime_db::transitions::QueueOperation::Settle,
            mutation: crate::runtime_db::transitions::QueueMutation::CompareAndSet {
                expected,
                record: dropped,
            },
            scheduler_claim_work_item: None,
            agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(guard.state.clone())),
                record: Box::new(next_state.clone()),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![
                AuditEvent::legacy(
                    "scheduler_authority_input_rejected",
                    serde_json::json!({
                        "message_id": message.id,
                        "agent_id": message.agent_id,
                        "scenario_class": scenario_class.as_str(),
                        "reason": reason,
                        "queue_disposition": "dropped",
                        "message_kind": message.kind,
                        "message_origin": message.origin,
                        "authority_class": message.authority_class,
                        "delivery_surface": message.delivery_surface,
                        "admission_context": message.admission_context,
                        "rejection_observation": rejection_observation,
                    }),
                ),
                invariant_event,
            ]
            .into_iter()
            .chain(
                recovery_failure
                    .as_ref()
                    .map(crate::types::brief_created_event_for)
                    .transpose()?,
            )
            .collect(),
            notify_scheduler: true,
            fault: self.runtime.take_transition_fault(),
            brief_evidence: recovery_failure.into_iter().collect(),
        };
        let operation_id = command.audit_events[0].id.clone();
        let commit = guard
            .commit_prepared_queue(
                operation_id,
                crate::runtime_db::transitions::PreparedQueueTransition::new(command),
            )
            .await?;
        if !commit.applied {
            return Ok(false);
        }
        drop(guard);
        self.runtime.apply_transition_commit(commit).await;
        Ok(true)
    }

    fn plan_execution_protocol_claim_from_captured(
        &self,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
        captured_tasks: &super::resident_task::CapturedTasks,
        message: &MessageEnvelope,
        scenario: &scheduler::CanonicalActivationScenario,
        attempt_id: &str,
        work_item: Option<(&crate::types::WorkItemRecord, u64)>,
        admitted_wait_id: Option<&str>,
        recovery_of_attempt_id: Option<String>,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        use super::resident_input_evidence::{ExecutionWorkPresence, ObservedWorkExecution};
        let work_presence = work_item
            .map(|(work, _)| inputs.execution_work_item(&work.id))
            .transpose()?
            .map(|observed| match observed {
                ObservedWorkExecution::Present(_) => ExecutionWorkPresence::Present,
                ObservedWorkExecution::Absent => ExecutionWorkPresence::Absent,
                ObservedWorkExecution::Pruned => ExecutionWorkPresence::Pruned,
            });
        let rejoin = match scenario {
            scheduler::CanonicalActivationScenario::ExactTaskRejoin { task_id, .. } => Some(
                super::task_reads::dispatch_task_rejoin(captured_tasks, task_id)?
                    .context("task rejoin requires qualified Task fence")?,
            ),
            _ => None,
        };
        self.plan_execution_protocol_claim_with_existing(
            inputs.execution_state_if_initialized()?,
            work_presence,
            rejoin,
            message,
            scenario,
            attempt_id,
            work_item,
            admitted_wait_id,
            recovery_of_attempt_id,
        )
    }
    #[cfg(test)]
    fn plan_execution_protocol_claim_for_fixture(
        &self,
        message: &MessageEnvelope,
        scenario: &scheduler::CanonicalActivationScenario,
        attempt_id: &str,
        work_item: Option<(&crate::types::WorkItemRecord, u64)>,
        admitted_wait_id: Option<&str>,
        recovery_of_attempt_id: Option<String>,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        // These synchronous reducer/provenance fixtures do not publish a queue
        // input. Their explicit durable readset is never a loaded read fallback.
        let existing = self
            .runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&message.agent_id)?;
        let presence = work_item.map(|(work, _)| {
            if existing
                .as_ref()
                .is_some_and(|x| x.work_items.contains_key(&work.id))
            {
                super::resident_input_evidence::ExecutionWorkPresence::Present
            } else {
                super::resident_input_evidence::ExecutionWorkPresence::Absent
            }
        });
        if existing
            .as_ref()
            .is_some_and(|state| state.attempts.contains_key(attempt_id))
        {
            return Ok(Default::default());
        }
        let rejoin = match scenario {
            scheduler::CanonicalActivationScenario::ExactTaskRejoin { task_id, .. } => {
                let task = self
                    .runtime
                    .inner
                    .storage
                    .latest_task_record(task_id)?
                    .context("fixture task rejoin requires durable Task")?;
                Some(tasks::task_rejoin_fence(&task)?)
            }
            _ => None,
        };
        self.plan_execution_protocol_claim_with_existing(
            existing,
            presence,
            rejoin,
            message,
            scenario,
            attempt_id,
            work_item,
            admitted_wait_id,
            recovery_of_attempt_id,
        )
    }

    fn plan_execution_protocol_claim_with_existing(
        &self,
        existing: Option<crate::domain::execution_protocol::ExecutionProtocolState>,
        work_presence: Option<super::resident_input_evidence::ExecutionWorkPresence>,
        rejoin: Option<crate::domain::execution_protocol::RejoinFence>,
        message: &MessageEnvelope,
        scenario: &scheduler::CanonicalActivationScenario,
        attempt_id: &str,
        work_item: Option<(&crate::types::WorkItemRecord, u64)>,
        admitted_wait_id: Option<&str>,
        recovery_of_attempt_id: Option<String>,
    ) -> Result<crate::runtime_db::transitions::ExecutionProtocolTransition> {
        use crate::domain::execution_protocol::{
            AdmitExecution, AdmittedFences, ExecutionAttempt, ExecutionAttemptState,
            ExecutionBinding, ExecutionPriority, ExecutionProtocolCommand, ExecutionProtocolState,
            ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity,
            RegisterWorkItemExecution, WorkItemExecutionRecord, WorkItemExecutionState,
        };

        if existing
            .as_ref()
            .is_some_and(|state| state.attempts.contains_key(attempt_id))
        {
            return Ok(crate::runtime_db::transitions::ExecutionProtocolTransition::default());
        }
        let source_revision = message
            .message_seq
            .filter(|revision| *revision > 0)
            .ok_or_else(|| anyhow!("canonical execution admission requires message sequence"))?;
        let authority_fences = self
            .runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_authority_fences(&message.agent_id)?;
        let source_identity = match scenario {
            scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation {
                work_item_id,
                ..
            } => ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: work_item_id.clone(),
            },
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. } => {
                ExecutionSourceIdentity::RuntimeRecovery {
                    recovery_id: message.id.clone(),
                }
            }
            scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. } => {
                ExecutionSourceIdentity::RuntimeRecovery {
                    recovery_id: message.id.clone(),
                }
            }
            scheduler::CanonicalActivationScenario::ExactTaskRejoin { task_id, .. } => {
                ExecutionSourceIdentity::TaskResult {
                    task_id: task_id.clone(),
                    result_message_id: message.id.clone(),
                }
            }
            scheduler::CanonicalActivationScenario::ExactWaitResume { wait_id, .. } => {
                if admitted_wait_id != Some(wait_id.as_str()) {
                    return Err(anyhow!(
                        "wait resume requires the exact admitted wait identity"
                    ));
                }
                ExecutionSourceIdentity::TriggeredWait {
                    wait_id: wait_id.clone(),
                    trigger_message_id: message.id.clone(),
                    ingress: execution_wait_ingress(message),
                }
            }
            scheduler::CanonicalActivationScenario::InternalFollowup { .. } => {
                ExecutionSourceIdentity::InternalFollowup {
                    message_id: message.id.clone(),
                }
            }
            scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                wait_id: Some(wait_id),
                ..
            } => ExecutionSourceIdentity::TriggeredWait {
                wait_id: wait_id.clone(),
                trigger_message_id: message.id.clone(),
                ingress: None,
            },
            scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                wait_id: None,
                ..
            } => ExecutionSourceIdentity::QueueMessage {
                message_id: message.id.clone(),
            },
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. }
                if scheduler::runtime_owned_internal_followup(message) =>
            {
                ExecutionSourceIdentity::InternalFollowup {
                    message_id: message.id.clone(),
                }
            }
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. } => {
                ExecutionSourceIdentity::QueueMessage {
                    message_id: message.id.clone(),
                }
            }
        };
        let binding = if matches!(
            scenario,
            scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
                | scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. }
        ) {
            let predecessor = recovery_of_attempt_id
                .as_ref()
                .and_then(|id| existing.as_ref()?.attempts.get(id))
                .ok_or_else(|| {
                    anyhow!("provider recovery requires validated predecessor binding")
                })?;
            predecessor
                .binding
                .canonical_in_agent(&message.agent_id)
                .ok_or_else(|| anyhow!("provider recovery predecessor belongs to another agent"))?
        } else {
            work_item.map_or_else(
                || unbound_execution_binding(message, admitted_wait_id),
                |(work_item, _)| ExecutionBinding::for_work_item(&message.agent_id, &work_item.id),
            )
        };
        // Retained queue input resumes the interrupted lineage leaf, including
        // repeated recovery without a lifecycle delivery or TaskResult record.
        let interrupted_queue = recovery_of_attempt_id.is_none()
            && self
                .runtime
                .inner
                .runtime_db
                .queue_entries()
                .latest_for_preparation(&message.id)?
                .is_some_and(|queue| queue.status == QueueEntryStatus::Interrupted);
        let recovery_of_attempt_id = recovery_of_attempt_id.or_else(|| {
            if !interrupted_queue {
                return None;
            }
            let existing = existing.as_ref()?;
            existing.attempts.values().find_map(|prior| {
                (prior.state == ExecutionAttemptState::Interrupted
                    && canonical_lifecycle_attempt_lineage_is_valid(
                        existing,
                        message,
                        scenario,
                        &prior.attempt_id,
                    )
                    && !existing.attempts.values().any(|successor| {
                        successor.recovery_of_attempt_id.as_deref()
                            == Some(prior.attempt_id.as_str())
                    })
                    && prior.source_message_id.as_deref() == Some(message.id.as_str())
                    && (prior.source.identity == source_identity
                        || execution_attempt_matches_scenario(prior, message, scenario))
                    && prior.source.generation == source_revision
                    && prior.binding.matches_in_agent(&binding, &message.agent_id)
                    && prior.provenance.origin
                        == canonical_execution_origin_for_scenario(message, scenario)
                    && prior.provenance.trust
                        == canonical_execution_trust_for_scenario(message, scenario))
                .then(|| prior.attempt_id.clone())
            })
        });
        let mut commands = Vec::with_capacity(2);
        let (work_item_source_revision, work_item_generation) =
            if let Some((work_item, scheduling_generation)) = work_item {
                let existing_record = existing
                    .as_ref()
                    .and_then(|state| state.work_items.get(&work_item.id));
                if existing_record.is_none() {
                    if work_presence
                        != Some(super::resident_input_evidence::ExecutionWorkPresence::Absent)
                    {
                        return Err(
                        super::resident_input_evidence::InputEvidenceReadError::NeedsPreparation(
                            super::resident_input_evidence::InputEvidenceKey::new(
                                super::resident_input_evidence::InputEvidenceFamily::WorkExecution,
                                &work_item.id,
                            ),
                        )
                        .into(),
                    );
                    }
                    let state = if let Some(wait_id) = admitted_wait_id {
                        WorkItemExecutionState::Waiting {
                            generation: scheduling_generation,
                            wait: crate::domain::execution_protocol::WaitReference {
                                wait_id: wait_id.to_string(),
                            },
                        }
                    } else {
                        WorkItemExecutionState::Runnable {
                            generation: scheduling_generation,
                            recovery_ref: None,
                        }
                    };
                    commands.push(ExecutionProtocolCommand::RegisterWorkItem(Box::new(
                        RegisterWorkItemExecution {
                            work_item_id: work_item.id.clone(),
                            record: WorkItemExecutionRecord {
                                source_revision: work_item.revision.max(1),
                                state,
                            },
                        },
                    )));
                }
                (
                    Some(
                        existing_record
                            .map_or(work_item.revision.max(1), |record| record.source_revision),
                    ),
                    Some(
                        existing_record.map_or(scheduling_generation, |record| record.generation()),
                    ),
                )
            } else {
                (None, None)
            };
        commands.push(ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
            attempt: ExecutionAttempt {
                input_projection: None,
                attempt_id: attempt_id.to_owned(),
                agent_id: message.agent_id.clone(),
                source_message_id: Some(message.id.clone()),
                source: ExecutionSource {
                    identity: source_identity,
                    generation: source_revision,
                },
                binding,
                provenance: ExecutionProvenance {
                    origin: canonical_execution_origin_for_scenario(message, scenario),
                    trust: canonical_execution_trust_for_scenario(message, scenario),
                    priority: match message.priority {
                        Priority::Interject => ExecutionPriority::Interject,
                        Priority::Next => ExecutionPriority::Next,
                        Priority::Normal => ExecutionPriority::Normal,
                        Priority::Background => ExecutionPriority::Background,
                    },
                    correlation_id: message.correlation_id.clone(),
                    causation_id: message.causation_id.clone(),
                },
                admitted_fences: AdmittedFences {
                    source_revision,
                    work_item_source_revision,
                    work_item_generation,
                    rejoin,
                    agent_control_revision: authority_fences.agent_control_revision,
                    host_registry_revision: authority_fences.host_registry_revision,
                },
                state: ExecutionAttemptState::Open,
                run_id: None,
                turn_id: message.turn_id.clone(),
                recovery_of_attempt_id,
                terminal_outcome_id: None,
                admitted_at: Utc::now().to_rfc3339(),
                terminal_at: None,
            },
        })));
        Ok(
            crate::runtime_db::transitions::ExecutionProtocolTransition {
                bootstrap: existing
                    .is_none()
                    .then(|| ExecutionProtocolState::empty(&message.agent_id)),
                commands,
            },
        )
    }

    /// `None` delegates to the normal provider recovery source validation.
    fn provider_recovery_exact_wait_authority(
        &self,
        message: &MessageEnvelope,
        execution: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
        work_item: &crate::types::WorkItemRecord,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
    ) -> Result<Option<bool>> {
        use crate::domain::execution_protocol::WorkItemExecutionState;
        let Some(execution) = execution else {
            return Ok(None);
        };
        let source =
            match super::provider_recovery::resolve_from_captured(inputs, message, execution) {
                Ok(source) => source,
                Err(error) if super::provider_recovery::is_preparation_error(&error) => {
                    return Err(error);
                }
                Err(_) => return Ok(None),
            };
        let Some(wait_id) = source.exact_wait_id() else {
            return Ok(None);
        };
        let Some(record) = execution.work_items.get(&work_item.id) else {
            return Ok(Some(false));
        };
        if record.source_revision != work_item.revision {
            return Ok(Some(false));
        }
        let waiting_generation = source
            .predecessor
            .admitted_fences
            .work_item_generation
            .and_then(|generation| generation.checked_add(1));
        let exact_authority = match &record.state {
            WorkItemExecutionState::Waiting { generation, wait } => {
                wait.wait_id == wait_id && Some(*generation) == waiting_generation
            }
            WorkItemExecutionState::Runnable {
                generation,
                recovery_ref: Some(recovery_ref),
            } if recovery_ref == "interrupted" => {
                let interrupted = self
                    .runtime
                    .inner
                    .runtime_db
                    .queue_entries()
                    .latest(&message.id)?
                    .is_some_and(|entry| entry.status == QueueEntryStatus::Interrupted);
                interrupted
                    && source
                        .interrupted_initial_attempt(message, execution)
                        .is_some_and(|attempt| {
                            execution_attempt_matches_scenario(
                                attempt,
                                message,
                                &scheduler::CanonicalActivationScenario::ProviderRecovery {
                                    work_item_id: work_item.id.clone(),
                                },
                            ) && attempt.admitted_fences.work_item_source_revision
                                == Some(work_item.revision)
                                && attempt.admitted_fences.work_item_generation
                                    == waiting_generation
                                && attempt
                                    .admitted_fences
                                    .work_item_generation
                                    .and_then(|generation| generation.checked_add(1))
                                    == Some(*generation)
                        })
            }
            _ => false,
        };
        if !exact_authority {
            return Ok(Some(false));
        }
        // Only the failed exact continuation is recoverable, not ordinary work.
        Ok(Some(
            super::provider_recovery::resolved_exact_wait(
                &self.runtime.inner.storage,
                &source.root_message,
                &work_item.id,
                wait_id,
            )?
            .is_some(),
        ))
    }

    fn provider_recovery_source_attempt_id(
        &self,
        message: &MessageEnvelope,
        execution: Option<&crate::domain::execution_protocol::ExecutionProtocolState>,
        inputs: &super::resident_input_evidence::CapturedInputEvidence,
    ) -> Result<Option<String>> {
        let Some(execution) = execution else {
            return Ok(None);
        };
        match super::provider_recovery::resolve_from_captured(inputs, message, execution) {
            Ok(source) => {
                let interrupted = self
                    .runtime
                    .inner
                    .runtime_db
                    .queue_entries()
                    .latest_for_preparation(&message.id)?
                    .is_some_and(|entry| entry.status == QueueEntryStatus::Interrupted);
                Ok(if interrupted {
                    source
                        .interrupted_initial_attempt(message, execution)
                        .map(|attempt| attempt.attempt_id.clone())
                } else {
                    Some(source.predecessor.attempt_id)
                })
            }
            Err(error) if super::provider_recovery::is_preparation_error(&error) => Err(error),
            Err(_) => Ok(None),
        }
    }

    #[inline(never)]
    fn defer_or_quarantine_queue_head<'b>(
        &'b self,
        candidate: &'b QueueCandidate,
        cause: QueueHeadNoProgressCause,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RunLoopPoll>> + Send + 'b>>
    {
        Box::pin(self.defer_or_quarantine_queue_head_inner(candidate, cause))
    }

    async fn defer_or_quarantine_queue_head_inner(
        &self,
        candidate: &QueueCandidate,
        cause: QueueHeadNoProgressCause,
    ) -> Result<RunLoopPoll> {
        let scenario_class = cause.scenario_class();
        let reason = cause.reason();
        let expected = self
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&candidate.message.id)?
            .ok_or_else(|| anyhow!("deferred queue head is missing durable state"))?;
        if !matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            return Ok(RunLoopPoll::Idle);
        }
        let mut quarantined = expected.clone();
        quarantined.status = QueueEntryStatus::Quarantined;
        quarantined.updated_at = self.runtime.now();

        let mut guard = self.runtime.begin_mutation().await?;
        if !self
            .queue_candidate_is_selected(&mut guard, candidate)
            .await?
        {
            return Ok(RunLoopPoll::Idle);
        }
        let mut next_state = guard.state.clone();
        next_state.pending = guard.queue.len().saturating_sub(1);
        let command = crate::runtime_db::transitions::QueueHeadNoProgressCommand {
            agent_id: candidate.message.agent_id.clone(),
            expected,
            quarantined,
            agent_state: crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(guard.state.clone())),
                record: Box::new(next_state.clone()),
            },
            reason: reason.into(),
            scenario_class: scenario_class.map(|scenario| scenario.as_str().to_string()),
            max_attempts: QUEUE_HEAD_NO_PROGRESS_MAX_ATTEMPTS,
            fault: self.runtime.take_transition_fault(),
        };
        let prepared =
            crate::runtime_db::transitions::PreparedInputTransition::queue_head_no_progress(
                guard.input_evidence_scope(),
                crate::ids::audit_event_id(),
                Utc::now(),
                command,
            )?;
        let (commit, outcome) = guard.commit_prepared_queue_progress(prepared).await?;
        let Some(outcome) = outcome else {
            return Ok(RunLoopPoll::Idle);
        };
        let quarantined = matches!(
            outcome,
            crate::runtime_db::transitions::QueueHeadNoProgressOutcome::Quarantined { .. }
        );
        drop(guard);
        self.runtime.apply_transition_commit(commit).await;
        Ok(if quarantined {
            RunLoopPoll::Idle
        } else {
            RunLoopPoll::AuthorityBlocked
        })
    }

    fn posture_decision(
        boundary: &'static str,
        reason: &'static str,
        previous_status: &AgentStatus,
        next_status: &AgentStatus,
        evidence: Vec<String>,
    ) -> AuditEvent {
        AuditEvent::legacy(
            "scheduler_posture_decision",
            serde_json::json!({
                "boundary": boundary,
                "reason": reason,
                "previous_status": previous_status,
                "next_status": next_status,
                "evidence": evidence,
            }),
        )
    }
}

pub(super) fn canonical_activation_id(message_id: &str) -> String {
    format!("activation:message:{message_id}")
}

fn scheduler_work_item_claim_conflict(error: &anyhow::Error) -> bool {
    crate::runtime_db::retryable_state_transition_conflict(error)
        .is_some_and(|conflict| conflict.domain() == "scheduler_claim_work_item")
}

fn scheduler_wait_snapshot_conflict(
    error: &anyhow::Error,
    wait_transition: Option<&crate::runtime_db::transitions::QueueWaitTransition>,
) -> bool {
    let Some(wait) = wait_transition else {
        return false;
    };
    error.chain().any(|source| {
        let Some(conflict) = source.downcast_ref::<RuntimeStateTransitionConflict>() else {
            return false;
        };
        if conflict.domain() == "wait_condition_trigger" {
            return conflict.retryable() && conflict.record_id() == wait.expected.id;
        }
        let Some(crate::runtime_db::transitions::WorkItemMutation::Update {
            record,
            expected_revision,
        }) = wait.work_item.as_ref()
        else {
            return false;
        };
        // Only a newer snapshot of this wait's owner invalidates the whole plan.
        conflict.domain() == "work_item"
            && conflict.record_id() == record.id
            && matches!(
                conflict.code(),
                "revision_conflict" | "same_revision_payload_conflict"
            )
            && conflict.expected_revision() == Some(*expected_revision)
            && conflict
                .actual_revision()
                .is_some_and(|actual| actual > *expected_revision)
    })
}

fn align_execution_claim_with_wait_transition(
    execution_protocol: &mut crate::runtime_db::transitions::ExecutionProtocolTransition,
    wait_transition: Option<&crate::runtime_db::transitions::QueueWaitTransition>,
) -> Result<()> {
    let Some(crate::runtime_db::transitions::WorkItemMutation::Update { record, .. }) =
        wait_transition.and_then(|transition| transition.work_item.as_ref())
    else {
        return Ok(());
    };
    let Some(admit_index) = execution_protocol.commands.iter().position(|command| {
        matches!(
            command,
            crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(_)
        )
    }) else {
        return Ok(());
    };
    let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(admit) =
        &mut execution_protocol.commands[admit_index]
    else {
        unreachable!("admit index was selected by variant");
    };
    let Some(work_item_id) = admit.attempt.binding.work_item_id() else {
        return Ok(());
    };
    if work_item_id != record.id {
        return Err(anyhow!(
            "wait transition WorkItem does not match execution admission binding"
        ));
    }
    let Some(expected_source_revision) = admit.attempt.admitted_fences.work_item_source_revision
    else {
        return Err(anyhow!(
            "WorkItem wait admission is missing its source revision fence"
        ));
    };
    if record.revision == expected_source_revision {
        return Ok(());
    }
    if record.revision < expected_source_revision {
        return Err(anyhow!(
            "wait transition WorkItem revision precedes execution admission fence"
        ));
    }
    admit.attempt.admitted_fences.work_item_source_revision = Some(record.revision);
    let command_id = format!(
        "advance:{}:work_item_source_revision",
        admit.attempt.attempt_id
    );
    execution_protocol.commands.insert(
        admit_index,
        crate::domain::execution_protocol::ExecutionProtocolCommand::AdvanceWorkItemSourceRevision(
            crate::domain::execution_protocol::AdvanceWorkItemSourceRevision {
                command_id,
                work_item_id: record.id.clone(),
                expected_source_revision,
                source_revision: record.revision,
            },
        ),
    );
    Ok(())
}

fn require_interrupted_source_allocations(
    inputs: &super::resident_input_evidence::CapturedInputEvidence,
    source: &str,
) -> Result<()> {
    inputs.execution_interrupted_attempts_for_source(source)?;
    Ok(())
}

fn execution_wait_ingress(
    message: &MessageEnvelope,
) -> Option<crate::domain::execution_protocol::ExecutionWaitIngress> {
    scheduler::runtime_owned_internal_followup(message).then_some(
        crate::domain::execution_protocol::ExecutionWaitIngress::RuntimeOwnedInternalFollowup,
    )
}

fn execution_attempt_matches_scenario(
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
    message: &MessageEnvelope,
    scenario: &scheduler::CanonicalActivationScenario,
) -> bool {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;

    if attempt.agent_id != message.agent_id
        || !attempt.binding.matches_agent_partition(&attempt.agent_id)
        || attempt.source_message_id.as_deref() != Some(message.id.as_str())
        || attempt.provenance.origin != canonical_execution_origin_for_scenario(message, scenario)
        || attempt.provenance.trust != canonical_execution_trust_for_scenario(message, scenario)
    {
        return false;
    }
    if let ExecutionSourceIdentity::TriggeredWait {
        ingress: Some(ingress),
        ..
    } = &attempt.source.identity
    {
        if Some(*ingress) != execution_wait_ingress(message) {
            return false;
        }
    }
    let lifecycle = attempt.has_agent_lifecycle_binding();
    match (
        &attempt.source.identity,
        attempt.binding.work_item_id(),
        scenario,
    ) {
        (
            ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: source_work_item_id,
            },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation {
                work_item_id: expected,
                ..
            },
        ) => source_work_item_id == expected && work_item_id == expected,
        (
            ExecutionSourceIdentity::RuntimeRecovery { recovery_id },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::ProviderRecovery {
                work_item_id: expected,
            },
        ) => recovery_id == &message.id && work_item_id == expected,
        (
            ExecutionSourceIdentity::RuntimeRecovery { recovery_id },
            None,
            scheduler::CanonicalActivationScenario::UnboundProviderRecovery { agent_id },
        ) => recovery_id == &message.id && agent_id == &message.agent_id,
        (
            ExecutionSourceIdentity::InternalFollowup { message_id },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::InternalFollowup {
                work_item_id: expected,
            },
        ) => message_id == &message.id && work_item_id == expected,
        (
            ExecutionSourceIdentity::TaskResult {
                task_id,
                result_message_id,
            },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::ExactTaskRejoin {
                task_id: expected_task,
                work_item_id: expected_work_item,
                ..
            },
        ) => {
            task_id == expected_task
                && result_message_id == &message.id
                && work_item_id == expected_work_item
        }
        (
            ExecutionSourceIdentity::TriggeredWait {
                wait_id,
                trigger_message_id,
                ..
            },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::ExactWaitResume {
                owner:
                    crate::domain::scheduler::SchedulerOwner::WorkItem {
                        work_item_id: expected_work_item,
                    },
                wait_id: expected_wait,
            },
        ) => {
            wait_id == expected_wait
                && trigger_message_id == &message.id
                && work_item_id == expected_work_item
        }
        (
            ExecutionSourceIdentity::TriggeredWait {
                wait_id,
                trigger_message_id,
                ..
            },
            None,
            scheduler::CanonicalActivationScenario::ExactWaitResume {
                owner:
                    crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
                        agent_id: expected_agent,
                    },
                wait_id: expected_wait,
            },
        ) => {
            wait_id == expected_wait
                && trigger_message_id == &message.id
                && lifecycle
                && &attempt.agent_id == expected_agent
        }
        (
            ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id },
            None,
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
                agent_id: expected_agent,
            },
        ) if lifecycle => message_id == &message.id && &attempt.agent_id == expected_agent,
        (
            ExecutionSourceIdentity::QueueMessage { message_id },
            None,
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
                agent_id: expected_agent,
            },
        ) => {
            message_id == &message.id
                && expected_agent == &message.agent_id
                && attempt
                    .binding
                    .interaction_id()
                    .is_some_and(|interaction_id| {
                        message.trusted_interaction_id().as_deref() == Some(interaction_id)
                    })
        }
        (
            ExecutionSourceIdentity::QueueMessage { message_id },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                work_item_id: expected,
                wait_id: None,
            },
        ) => message_id == &message.id && work_item_id == expected,
        (
            ExecutionSourceIdentity::TriggeredWait {
                wait_id,
                trigger_message_id,
                ..
            },
            Some(work_item_id),
            scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput {
                work_item_id: expected,
                wait_id: Some(expected_wait),
            },
        ) => {
            wait_id == expected_wait
                && trigger_message_id == &message.id
                && work_item_id == expected
        }
        _ => false,
    }
}

pub(crate) fn canonical_lifecycle_scenario_for_attempt(
    message: &MessageEnvelope,
    attempt: &crate::domain::execution_protocol::ExecutionAttempt,
) -> Option<scheduler::CanonicalActivationScenario> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;

    if !attempt.has_agent_lifecycle_binding() {
        return None;
    }
    match &attempt.source.identity {
        ExecutionSourceIdentity::TriggeredWait { wait_id, .. } => {
            Some(scheduler::CanonicalActivationScenario::ExactWaitResume {
                owner: crate::domain::scheduler::SchedulerOwner::AgentLifecycle {
                    agent_id: attempt.agent_id.clone(),
                },
                wait_id: wait_id.clone(),
            })
        }
        ExecutionSourceIdentity::QueueMessage { .. }
        | ExecutionSourceIdentity::InternalFollowup { .. } => Some(
            scheduler::CanonicalActivationScenario::LifecycleExternalNudge {
                agent_id: attempt.agent_id.clone(),
            },
        ),
        _ => None,
    }
    .filter(|scenario| execution_attempt_matches_scenario(attempt, message, scenario))
}

pub(crate) fn canonical_lifecycle_attempt_lineage_is_valid(
    state: &crate::domain::execution_protocol::ExecutionProtocolState,
    message: &MessageEnvelope,
    scenario: &scheduler::CanonicalActivationScenario,
    leaf_attempt_id: &str,
) -> bool {
    let canonical_root = canonical_activation_id(&message.id);
    let mut current_id = leaf_attempt_id;
    let mut visited = std::collections::BTreeSet::new();

    loop {
        if !visited.insert(current_id) {
            return false;
        }
        let Some(current) = state.attempts.get(current_id) else {
            return false;
        };
        if !execution_attempt_matches_scenario(current, message, scenario) {
            return false;
        }
        if current.attempt_id == canonical_root {
            return current.recovery_of_attempt_id.is_none();
        }
        let Some(predecessor_id) = current.recovery_of_attempt_id.as_deref() else {
            return false;
        };
        let Some(predecessor) = state.attempts.get(predecessor_id) else {
            return false;
        };
        if predecessor.state
            != crate::domain::execution_protocol::ExecutionAttemptState::Interrupted
        {
            return false;
        }
        current_id = predecessor_id;
    }
}

fn canonical_claim_hard_blocker(
    scenario_class: crate::domain::scheduler::SchedulerScenarioClass,
    blocker_code: &'static str,
) -> CanonicalClaimOutcome {
    CanonicalClaimOutcome::HardBlocker(CanonicalClaimHardBlocker {
        scenario_class,
        blocker_code,
    })
}

pub(super) fn canonical_wait_trigger_id(message: &MessageEnvelope) -> String {
    for key in [
        "task_result_id",
        "callback_delivery_id",
        "external_trigger_id",
        "timer_id",
    ] {
        if let Some(value) = message.source_refs.get(key) {
            return format!("{key}:{value}");
        }
    }
    match &message.origin {
        MessageOrigin::Task { task_id } => format!("task:{task_id}"),
        MessageOrigin::Callback { descriptor_id, .. } => {
            format!("callback:{descriptor_id}")
        }
        MessageOrigin::Timer { timer_id } => format!("timer:{timer_id}"),
        _ => format!("message:{}", message.id),
    }
}

fn canonical_execution_origin(
    message: &MessageEnvelope,
) -> crate::domain::execution_protocol::ExecutionOrigin {
    use crate::domain::execution_protocol::ExecutionOrigin;
    match message.origin {
        MessageOrigin::Operator { .. } => ExecutionOrigin::Operator,
        MessageOrigin::Channel { .. } => ExecutionOrigin::Channel,
        MessageOrigin::Webhook { .. } => ExecutionOrigin::Webhook,
        MessageOrigin::Callback { .. } => ExecutionOrigin::Callback,
        MessageOrigin::Timer { .. } => ExecutionOrigin::Timer,
        MessageOrigin::System { .. } => ExecutionOrigin::System,
        MessageOrigin::Task { .. } => ExecutionOrigin::Task,
    }
}

fn canonical_execution_trust(
    message: &MessageEnvelope,
) -> crate::domain::execution_protocol::ExecutionTrust {
    use crate::domain::execution_protocol::ExecutionTrust;
    if crate::wake_contract::is_agent_message(message) {
        // Legacy envelopes retain their original label, not its privileges.
        return ExecutionTrust::RuntimeInstruction;
    }
    match message.effective_authority_class() {
        crate::types::AuthorityClass::OperatorInstruction => ExecutionTrust::OperatorInstruction,
        crate::types::AuthorityClass::RuntimeInstruction => ExecutionTrust::RuntimeInstruction,
        crate::types::AuthorityClass::IntegrationSignal => ExecutionTrust::IntegrationSignal,
        crate::types::AuthorityClass::ExternalEvidence => ExecutionTrust::ExternalEvidence,
    }
}

fn unbound_execution_binding(
    message: &MessageEnvelope,
    admitted_wait_id: Option<&str>,
) -> ExecutionBinding {
    if admitted_wait_id.is_none() {
        if let Some(interaction_id) = message.trusted_interaction_id() {
            return ExecutionBinding::for_conversation(&message.agent_id, interaction_id);
        }
    }
    ExecutionBinding::agent_lifecycle(&message.agent_id)
}

fn canonical_execution_origin_for_scenario(
    message: &MessageEnvelope,
    scenario: &scheduler::CanonicalActivationScenario,
) -> crate::domain::execution_protocol::ExecutionOrigin {
    use crate::domain::execution_protocol::ExecutionOrigin;
    match scenario {
        scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation { .. } => {
            ExecutionOrigin::System
        }
        scheduler::CanonicalActivationScenario::ProviderRecovery { .. } => {
            ExecutionOrigin::RuntimeRecovery
        }
        scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. } => {
            ExecutionOrigin::RuntimeRecovery
        }
        scheduler::CanonicalActivationScenario::InternalFollowup { .. }
            if !scheduler::runtime_owned_internal_followup(message) =>
        {
            ExecutionOrigin::System
        }
        scheduler::CanonicalActivationScenario::ExactTaskRejoin { .. } => ExecutionOrigin::Task,
        scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput { .. } => {
            ExecutionOrigin::Operator
        }
        scheduler::CanonicalActivationScenario::InternalFollowup { .. }
        | scheduler::CanonicalActivationScenario::ExactWaitResume { .. }
        | scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. } => {
            canonical_execution_origin(message)
        }
    }
}

fn canonical_execution_trust_for_scenario(
    message: &MessageEnvelope,
    scenario: &scheduler::CanonicalActivationScenario,
) -> crate::domain::execution_protocol::ExecutionTrust {
    use crate::domain::execution_protocol::ExecutionTrust;
    match scenario {
        scheduler::CanonicalActivationScenario::WorkItemAutonomousContinuation { .. }
        | scheduler::CanonicalActivationScenario::ProviderRecovery { .. }
        | scheduler::CanonicalActivationScenario::UnboundProviderRecovery { .. }
        | scheduler::CanonicalActivationScenario::ExactTaskRejoin { .. } => {
            ExecutionTrust::RuntimeInstruction
        }
        scheduler::CanonicalActivationScenario::InternalFollowup { .. }
            if !scheduler::runtime_owned_internal_followup(message) =>
        {
            ExecutionTrust::RuntimeInstruction
        }
        scheduler::CanonicalActivationScenario::ExplicitlyBoundOperatorInput { .. } => {
            canonical_execution_trust(message)
        }
        scheduler::CanonicalActivationScenario::InternalFollowup { .. }
        | scheduler::CanonicalActivationScenario::ExactWaitResume { .. }
        | scheduler::CanonicalActivationScenario::LifecycleExternalNudge { .. } => {
            canonical_execution_trust(message)
        }
    }
}

pub(super) fn apply_bootstrap_recovered_projection(
    state: &mut AgentState,
    facts: BootstrapRecoveryFacts,
) -> bool {
    if matches!(state.status, AgentStatus::Stopped) {
        return false;
    }

    let previous_status = state.status.clone();
    let previous_run_id = state.current_run_id.clone();
    state.current_run_id = None;

    if state.pending > 0 || facts.queued_messages > 0 || state.has_pending_wake() {
        state.status = AgentStatus::AwakeIdle;
    } else if matches!(
        state.status,
        AgentStatus::Booting | AgentStatus::AwakeRunning | AgentStatus::AwaitingTask
    ) {
        state.status = AgentStatus::AwakeIdle;
    }

    state.status != previous_status || state.current_run_id != previous_run_id
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_dispatch_tests.rs"]
mod task_dispatch_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "message_wait_reply_claim_tests.rs"]
mod message_wait_reply_claim_tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod missing_tool_execution_evidence_tests;
