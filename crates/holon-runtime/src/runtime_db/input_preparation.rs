//! Explicit owner-held preparation, never a context reader fallback.

use crate::diagnostics::attribution;
use anyhow::{ensure, Result};
use rusqlite::Transaction;

mod scheduling_capture;
pub(crate) mod turn_inputs;

#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "b")))]
pub(crate) mod recovery_fixture;
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod recovery_tests;

use super::{
    bootstrap_inputs::prepare_pending_queue_read_tx,
    context_inputs::{ContextDurableRead, ContextScopeFacts},
    episode_snapshot::{load_episode_memory_snapshot_in, EpisodeMemoryLoadScope},
    input_evidence_snapshot::{
        prepare_input_evidence_with_scope_read_tx, InputEvidenceBootstrapSnapshot,
        InputEvidenceLoadRequest, InputEvidenceSnapshotError,
    },
};
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceScope, ResidentInputEvidence,
        },
        resident_state::ResidentEpisodes,
        versioned_domain::{ScopeLiveness, SnapshotLoadAccess},
    },
    types::{AgentState, MessageEnvelope},
};

pub(crate) struct PreparedInputRead {
    pub facts: ContextScopeFacts,
    pub episodes: ResidentEpisodes,
    pub inputs: ResidentInputEvidence,
    pub pending: Vec<MessageEnvelope>,
    /// Scheduling membership for the ordinary owner read, independent of source proof.
    pub queue: Option<crate::queue::RuntimeQueue>,
    pub queue_posture: crate::queue::QueuePostureFacts,
    pub scheduler_events: Option<super::current_query::SchedulerEventFacts>,
    pub work: Option<std::sync::Arc<crate::runtime::resident_work::ResidentWorkDomain>>,
    pub tasks: Option<std::sync::Arc<crate::runtime::resident_task::ResidentTaskDomain>>,
    pub scheduling: std::sync::Arc<crate::runtime::resident_scheduling::ResidentSchedulingDomain>,
}

/// The caller holds the original Ready owner reservation throughout this
/// transaction and installation. Only qualification sidecars may be written.
#[cfg(test)]
pub(crate) fn prepare_input_domains_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        published_state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOnly,
        None,
        None,
        None,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Explicit preparation for an already admitted cleanup, after owner identity
/// validation. Deleting reads only this scope's fixed/current qualification.
#[cfg(test)]
pub(crate) fn prepare_existing_admission_cleanup_domains_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        published_state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        None,
        None,
        None,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Original positive receipt recovery installs current Work and Input from
/// one view. The receipt supplies finite selectors, never old body authority.
#[cfg(test)]
pub(crate) fn prepare_original_input_recovery_with_work_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work_request: &crate::runtime::resident_work::WorkCaptureRequest,
    task_request: &crate::runtime::resident_task::TaskCaptureRequest,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        published_state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work_request),
        Some(task_request),
        None,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

pub(crate) fn prepare_original_input_recovery_with_queries_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
    tasks: &crate::runtime::resident_task::TaskCaptureRequest,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        Some(tasks),
        query,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Only the original positive Task receipt recovery writer calls this entry.
/// Input, Work and Task roots are closed in its current view; Task acquisition
/// came from a reader candidate and is never repeated by the writer loader.
pub(crate) fn prepare_original_input_recovery_with_task_candidate_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
    tasks: &crate::runtime::resident_task::TaskCaptureRequest,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    candidate: super::task_recovery::TaskRecoveryCandidate,
) -> Result<PreparedInputRead> {
    prepare_input_domains_with_task_candidate_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        Some(tasks),
        query,
        None,
        SnapshotLoadAccess::PublishCoverage,
        Some(candidate),
        None,
    )
}

pub(crate) fn prepare_control_recovery_with_queries_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
    tasks: &crate::runtime::resident_task::TaskCaptureRequest,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        Some(tasks),
        query,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Positive Episode receipt recovery prepares the live domains from the same
/// fresh transaction that resolved the original receipt. Receipt absence never
/// reaches this helper; it never starts body preparation on its own.
pub(crate) fn prepare_episode_recovery_domains_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
    tasks: &crate::runtime::resident_task::TaskCaptureRequest,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        Some(tasks),
        query,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Only a real Delivered Stop continuation may install fresh partial domains.
/// Task remains explicitly unprepared; this is not the ordinary Task loader.
pub(crate) fn prepare_partial_task_stop_input_recovery_tx(
    tx: &Transaction<'_>,
    view: &super::task_stop::TaskStopSparseReadView<'_, '_>,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
) -> Result<PreparedInputRead> {
    view.validate_read_view_tx(tx, view.scope())?;
    let super::input_mutation_receipts::InputMutationResult::TaskStopPhase { ack } =
        &view.receipt().outcome.result
    else {
        anyhow::bail!("partial Stop recovery lacks its original phase ACK");
    };
    ensure!(
        matches!(&ack.result,Some(result) if matches!(result.outcome,super::task_stop::TaskStopResultOutcome::Delivered{..})),
        "only actual Delivered Stop Result can install new partial State"
    );
    prepare_input_domains_inner_tx(
        tx,
        view.scope(),
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        None,
        None,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Explicit finite Scheduling preparation under the same existing owner and State.
#[cfg(test)]
pub(crate) fn prepare_input_with_scheduling_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    scheduling: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
) -> Result<PreparedInputRead> {
    prepare_input_domains_inner_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOnly,
        None,
        None,
        None,
        Some(scheduling),
        SnapshotLoadAccess::PublishCoverage,
    )
}
pub(in crate::runtime_db) fn prepare_child_terminal_input_recovery_tx(
    tx: &Transaction<'_>,
    view: &super::child_task_terminal::OriginalChildTerminalReadView<'_, '_>,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    work: &crate::runtime::resident_work::WorkCaptureRequest,
    tasks: &crate::runtime::resident_task::TaskCaptureRequest,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
) -> Result<PreparedInputRead> {
    let super::input_mutation_receipts::InputMutationResult::ChildTaskTerminal { ack } =
        &view.receipt().outcome.result
    else {
        anyhow::bail!("child recovery lacks its original terminal ACK");
    };
    let scope = &ack.original.scope;
    view.validate_tx(tx, scope)?;
    ensure!(
        view.mode(scope)? == super::child_task_terminal::ChildTaskTerminalInstallMode::Current,
        "child primary recovery cannot manufacture State"
    );
    prepare_input_domains_inner_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        ScopeLiveness::ActiveOrDeletingRecovery,
        Some(work),
        Some(tasks),
        query,
        None,
        SnapshotLoadAccess::PublishCoverage,
    )
}

/// Rebuild from existing qualifications without reserving SQLite's writer.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn load_input_with_scheduling_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    scheduling: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
    liveness: ScopeLiveness,
) -> Result<PreparedInputRead> {
    prepare_input_domains_with_task_candidate_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        liveness,
        None,
        None,
        None,
        Some(scheduling),
        SnapshotLoadAccess::ReadOnly,
        None,
        None,
    )
}

/// Rebuild from existing qualifications with explicit preparation attribution
/// (e.g. `OwnerChange` vs `ValidatedRecovery`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_input_with_scheduling_for_source_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    scheduling: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
    liveness: ScopeLiveness,
    source: super::input_evidence_snapshot::InputPreparationSource,
) -> Result<PreparedInputRead> {
    prepare_input_domains_with_task_candidate_tx(
        tx,
        scope,
        state,
        request,
        recent_episode_limit,
        budget,
        liveness,
        None,
        None,
        None,
        Some(scheduling),
        SnapshotLoadAccess::ReadOnly,
        None,
        Some(source),
    )
}

/// Incremental `CoverageMiss` read (#5810): reuses verified resident
/// `Episodes`, `Scheduling`, and `ResidentInputEvidence` metadata/records for
/// the same `(agent_id, identity_incarnation, owner_epoch)` while loading only
/// uncovered window/root deltas from `VersionedEvidenceCache` and SQLite.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_incremental_input_with_scheduling_for_source_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    base_inputs: Option<&ResidentInputEvidence>,
    base_episodes: Option<&ResidentEpisodes>,
    base_scheduling: Option<
        &std::sync::Arc<crate::runtime::resident_scheduling::ResidentSchedulingDomain>,
    >,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    scheduling_capture: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
    liveness: ScopeLiveness,
    source: super::input_evidence_snapshot::InputPreparationSource,
) -> Result<PreparedInputRead> {
    use rusqlite::OptionalExtension as _;

    let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
    let facts = scope_read.facts();
    validate_preparation_scope(facts, scope, state, liveness)?;
    let scheduling_request = scheduling_capture::PreparedSchedulingRequest::new(
        scope,
        Some(scheduling_capture),
        request.record_limit,
        request.byte_limit,
        budget,
    )?;
    let queue_timer = attribution::INPUT_PREPARE_QUEUE.start();
    let pending_read = prepare_pending_queue_read_tx(tx, scope, budget)?;
    ensure!(
        pending_read.count == state.pending,
        "input preparation canonical pending queue differs from State: canonical={}, published={}",
        pending_read.count,
        state.pending
    );
    drop(queue_timer);

    let episode_scope = EpisodeMemoryLoadScope {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation,
    };
    let episode_timer = attribution::INPUT_PREPARE_EPISODES.start();
    let reused_episodes = if !liveness.allows_deleting_recovery() {
        base_episodes
            .map(|episodes| {
                super::episode_snapshot::verify_resident_episodes_current_in(
                    tx,
                    &episode_scope,
                    state,
                    episodes,
                    recent_episode_limit,
                )
            })
            .transpose()?
            .flatten()
    } else {
        None
    };
    let episodes = match reused_episodes {
        Some(episodes) => episodes,
        None => {
            let current = if liveness.allows_deleting_recovery() {
                super::episode_snapshot::load_episode_memory_for_input_recovery_in(
                    tx,
                    &episode_scope,
                    recent_episode_limit,
                )?
            } else {
                load_episode_memory_snapshot_in(tx, &episode_scope, recent_episode_limit, None)?
            }
            .require_current()?;
            ensure!(
                facts.identity.as_ref() == Some(&current.identity)
                    && facts.state.as_deref() == current.state.as_ref()
                    && facts.control_revision == current.control_revision,
                "prepared Episode domain does not share canonical read view"
            );
            ResidentEpisodes::bootstrap(
                &scope.agent_id,
                scope.identity_incarnation,
                recent_episode_limit,
                !current.has_more,
                current.episodes,
            )?
        }
    };
    drop(episode_timer);

    let queue_posture = pending_read.posture;
    let queue = Some(pending_read.read_queue()?);
    let mut request = request.borrowed();

    let scheduling_timer = attribution::INPUT_PREPARE_SCHEDULING.start();
    let reused_scheduling = match base_scheduling {
        Some(sched) if sched.scope() == scope => {
            let current_cov_json: Option<String> = tx
                .query_row(
                    "SELECT coverage_json FROM scheduling_domain_current WHERE agent_id = ?1",
                    [&scope.agent_id],
                    |row| row.get(0),
                )
                .optional()?;
            match current_cov_json {
                Some(raw)
                    if serde_json::from_str::<
                        crate::runtime::resident_scheduling::SchedulingCoverage,
                    >(&raw)
                    .ok()
                    .as_ref()
                        == Some(sched.coverage()) =>
                {
                    sched
                        .pending_wake_input_roots(scheduling_capture)
                        .ok()
                        .map(|roots| (std::sync::Arc::clone(sched), roots))
                }
                _ => None,
            }
        }
        _ => None,
    };
    let scheduling = match reused_scheduling {
        Some((sched, input_roots)) => {
            for key in &input_roots {
                request.insert_admitted_root(key.family, &key.id)?;
            }
            sched
        }
        None => {
            let loaded = super::scheduling_snapshot::load_scheduling_with_context_scope_tx(
                tx,
                scope,
                &scheduling_request.request,
                budget,
                liveness,
                &scope_read,
            )?
            .require_current()?;
            ensure!(
                loaded.facts.identity == facts.identity
                    && loaded.facts.state == facts.state
                    && loaded.facts.control_revision == facts.control_revision,
                "Scheduling preparation canonical view differs"
            );
            for key in &loaded.input_roots {
                request.insert_admitted_root(key.family, &key.id)?;
            }
            std::sync::Arc::new(loaded.resident)
        }
    };
    drop(scheduling_timer);

    let prepared =
        super::input_evidence_snapshot::load_input_evidence_incremental_with_scope_read_tx(
            tx,
            scope,
            base_inputs,
            request,
            liveness,
            scope_read,
            Some(source),
        )?;
    let input = match prepared {
        InputEvidenceBootstrapSnapshot::Current(input) => input,
        InputEvidenceBootstrapSnapshot::Retired {
            requested_scope,
            current_identity,
        } => {
            return Err(
                anyhow::Error::from(InputEvidenceSnapshotError::RetiredScope).context(format!(
                    "input preparation scope {:?} retired; current identity {:?}",
                    requested_scope, current_identity
                )),
            );
        }
    };
    Ok(PreparedInputRead {
        facts: input.facts,
        episodes,
        inputs: input.resident,
        pending: Vec::new(),
        queue,
        queue_posture,
        scheduler_events: liveness
            .allows_deleting_recovery()
            .then(|| super::current_query::SchedulerEventFacts::read(tx, &scope.agent_id))
            .transpose()?,
        work: None,
        tasks: None,
        scheduling,
    })
}

pub(crate) fn prepare_scheduling_for_input_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    budget: &InputEvidenceBudgetLedger,
    scheduling: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
    liveness: ScopeLiveness,
) -> Result<()> {
    let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
    validate_preparation_scope(read.facts(), scope, published_state, liveness)?;
    let scheduling = scheduling_capture::PreparedSchedulingRequest::new(
        scope,
        Some(scheduling),
        request.record_limit,
        request.byte_limit,
        budget,
    )?;
    super::scheduling_snapshot::prepare_scheduling_with_context_scope_tx(
        tx,
        scope,
        &scheduling.request,
        budget,
        liveness,
        &read,
    )?
    .require_current()?;
    Ok(())
}

pub(crate) fn prepare_scheduling_scope_for_read_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    liveness: ScopeLiveness,
) -> Result<()> {
    let read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
    validate_preparation_scope(read.facts(), scope, published_state, liveness)?;
    let budget = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let limits = budget.limits();
    let record_limit = usize::try_from(limits.record_limit)?;
    let byte_limit = usize::try_from(limits.history_per_agent_bytes)?;
    super::scheduling_snapshot::prepare_scheduling_with_context_scope_tx(
        tx,
        scope,
        &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
            capture: crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
            record_limit,
            byte_limit,
        },
        &budget,
        liveness,
        &read,
    )?
    .require_current()?;
    Ok(())
}

fn validate_preparation_scope(
    facts: &ContextScopeFacts,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    liveness: ScopeLiveness,
) -> Result<()> {
    if !facts.identity.as_ref().is_some_and(|identity| {
        identity.agent_id == scope.agent_id
            && identity.incarnation == scope.identity_incarnation
            && liveness.accepts(identity.status)
    }) {
        return Err(InputEvidenceSnapshotError::RetiredScope.into());
    }
    ensure!(
        facts.state.as_deref() == Some(published_state) && facts.control_revision.is_some(),
        "input preparation canonical State differs from its published root"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn prepare_input_domains_inner_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    liveness: ScopeLiveness,
    work_request: Option<&crate::runtime::resident_work::WorkCaptureRequest>,
    task_request: Option<&crate::runtime::resident_task::TaskCaptureRequest>,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    scheduling_capture: Option<&crate::runtime::resident_scheduling::SchedulingCaptureRequest>,
    access: SnapshotLoadAccess,
) -> Result<PreparedInputRead> {
    prepare_input_domains_with_task_candidate_tx(
        tx,
        scope,
        published_state,
        request,
        recent_episode_limit,
        budget,
        liveness,
        work_request,
        task_request,
        query,
        scheduling_capture,
        access,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_input_domains_with_task_candidate_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    published_state: &AgentState,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    liveness: ScopeLiveness,
    work_request: Option<&crate::runtime::resident_work::WorkCaptureRequest>,
    task_request: Option<&crate::runtime::resident_task::TaskCaptureRequest>,
    query: Option<&crate::runtime::task_queries::TaskQuerySelection>,
    scheduling_capture: Option<&crate::runtime::resident_scheduling::SchedulingCaptureRequest>,
    access: SnapshotLoadAccess,
    task_candidate: Option<super::task_recovery::TaskRecoveryCandidate>,
    source_override: Option<super::input_evidence_snapshot::InputPreparationSource>,
) -> Result<PreparedInputRead> {
    let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
    let facts = scope_read.facts();
    validate_preparation_scope(facts, scope, published_state, liveness)?;
    // The owned Scheduling selector must be admitted before its first clone.
    // Its guard lives beside the request through the nested Scheduling read.
    let scheduling_request = scheduling_capture::PreparedSchedulingRequest::new(
        scope,
        scheduling_capture,
        request.record_limit,
        request.byte_limit,
        budget,
    )?;
    // Queue membership is observed in the same cut without loading Message bodies.
    let queue_timer = attribution::INPUT_PREPARE_QUEUE.start();
    let pending_read = prepare_pending_queue_read_tx(tx, scope, budget)?;
    ensure!(
        pending_read.count == published_state.pending,
        "input preparation canonical pending queue differs from State: canonical={}, published={}",
        pending_read.count,
        published_state.pending
    );
    drop(queue_timer);
    let episode_scope = EpisodeMemoryLoadScope {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation,
    };
    let episode_timer = attribution::INPUT_PREPARE_EPISODES.start();
    let current = if liveness.allows_deleting_recovery() {
        super::episode_snapshot::load_episode_memory_for_input_recovery_in(
            tx,
            &episode_scope,
            recent_episode_limit,
        )?
    } else {
        load_episode_memory_snapshot_in(tx, &episode_scope, recent_episode_limit, None)?
    }
    .require_current()?;
    drop(episode_timer);
    let queue_posture = pending_read.posture;
    let (queue, pending) = match access {
        SnapshotLoadAccess::ReadOnly => (Some(pending_read.read_queue()?), Vec::new()),
        // Original-receipt recovery also returns the exact envelopes required
        // by its current publication adapter; that is not ordinary preparation.
        SnapshotLoadAccess::PublishCoverage => (None, pending_read.read_messages()?),
    };
    let mut request = request.borrowed();
    for message in &pending {
        request.insert_admitted_root(Family::Message, &message.id)?;
        // Snapshot preparation validates asserted recovery sources on its
        // same read view, including focused canonical absence observations.
    }
    let tasks = if let Some(capture) = task_request {
        let task = if let Some(candidate) = task_candidate {
            super::task_recovery::commit_task_recovery_candidate_tx(
                tx,
                scope,
                published_state,
                capture,
                &pending,
                request.record_limit,
                request.byte_limit,
                budget,
                query,
                candidate,
            )?
        } else {
            super::task_recovery::prepare_original_task_domains_with_queries_tx(
                tx,
                scope,
                published_state,
                capture,
                &pending,
                request.record_limit,
                request.byte_limit,
                budget,
                query,
            )?
        };
        for key in &task.input_roots {
            request.insert_admitted_root(key.family, &key.id)?;
        }
        Some(task)
    } else {
        None
    };
    let work = if let Some(capture) = work_request {
        let mut capture = capture.clone();
        if let Some(tasks) = &tasks {
            capture
                .mandatory_roots
                .extend(tasks.work_roots.iter().map(|id| {
                    crate::runtime::resident_work::WorkKey::new(
                        crate::runtime::resident_work::WorkFamily::Work,
                        id,
                    )
                }));
        }
        for message in &pending {
            capture
                .required_trigger_message_ids
                .insert(message.id.clone());
            if message.kind == crate::types::MessageKind::TaskResult {
                if let crate::types::MessageOrigin::Task { task_id } = &message.origin {
                    ensure!(
                        message.task_id.as_deref() == Some(task_id.as_str()),
                        "pending TaskResult source differs"
                    );
                    capture.required_task_ids.insert(task_id.clone());
                }
            }
        }
        capture
            .latest_result_work_ids
            .extend(published_state.current_work_item_id.clone());
        let selected = capture.latest_result_work_ids.clone();
        let prepared = super::work_snapshot::prepare_original_work_recovery_snapshot_tx(
            tx,
            scope,
            &super::work_snapshot::WorkDomainLoadRequest {
                capture,
                record_limit: request.record_limit,
                byte_limit: request.byte_limit,
            },
        )?
        .require_current()?;
        ensure!(
            prepared.facts.identity == facts.identity
                && prepared.facts.state == facts.state
                && prepared.facts.control_revision == facts.control_revision,
            "Work recovery canonical read view differs"
        );
        // History and receipt selectors retain Work bodies without promoting
        // their old completion sources to current execution dependencies.
        for key in super::work_snapshot::current_recovery_owning_input_roots(
            &prepared.resident,
            published_state,
        )? {
            request.insert_admitted_root(key.family, &key.id)?;
        }
        for id in selected.iter().filter_map(|id| {
            prepared
                .resident
                .coverage()
                .latest_results
                .get(id)
                .and_then(Option::as_ref)
                .map(|head| head.brief_id.as_str())
        }) {
            request.insert_admitted_completion_brief(id)?;
        }
        Some(std::sync::Arc::new(
            prepared.resident.with_budget(budget.clone())?,
        ))
    } else {
        None
    };
    let scheduling_timer = attribution::INPUT_PREPARE_SCHEDULING.start();
    let scheduling = match access {
        SnapshotLoadAccess::PublishCoverage => {
            super::scheduling_snapshot::prepare_scheduling_with_context_scope_tx
        }
        SnapshotLoadAccess::ReadOnly => {
            super::scheduling_snapshot::load_scheduling_with_context_scope_tx
        }
    }(
        tx,
        scope,
        &scheduling_request.request,
        budget,
        liveness,
        &scope_read,
    )?
    .require_current()?;
    ensure!(
        scheduling.facts.identity == facts.identity
            && scheduling.facts.state == facts.state
            && scheduling.facts.control_revision == facts.control_revision,
        "Scheduling preparation canonical view differs"
    );
    for key in &scheduling.input_roots {
        request.insert_admitted_root(key.family, &key.id)?;
    }
    let scheduling = std::sync::Arc::new(scheduling.resident);
    drop(scheduling_timer);
    let prepared = match access {
        SnapshotLoadAccess::PublishCoverage => {
            prepare_input_evidence_with_scope_read_tx(tx, scope, request, liveness, scope_read)?
        }
        SnapshotLoadAccess::ReadOnly => {
            super::input_evidence_snapshot::load_input_evidence_with_scope_read_for_source_tx(
                tx,
                scope,
                request,
                liveness,
                scope_read,
                source_override,
            )?
        }
    };
    let input = match prepared {
        InputEvidenceBootstrapSnapshot::Current(input) => input,
        InputEvidenceBootstrapSnapshot::Retired {
            requested_scope,
            current_identity,
        } => {
            return Err(
                anyhow::Error::from(InputEvidenceSnapshotError::RetiredScope).context(format!(
                    "input preparation scope {:?} retired; current identity {:?}",
                    requested_scope, current_identity
                )),
            );
        }
    };
    ensure!(
        input.facts.identity.as_ref() == Some(&current.identity)
            && input.facts.state.as_deref() == current.state.as_ref()
            && input.facts.control_revision == current.control_revision,
        "prepared domains do not share their canonical read view"
    );
    Ok(PreparedInputRead {
        facts: input.facts,
        episodes: ResidentEpisodes::bootstrap(
            &scope.agent_id,
            scope.identity_incarnation,
            recent_episode_limit,
            !current.has_more,
            current.episodes,
        )?,
        inputs: input.resident,
        pending,
        queue,
        queue_posture,
        scheduler_events: liveness
            .allows_deleting_recovery()
            .then(|| super::current_query::SchedulerEventFacts::read(tx, &scope.agent_id))
            .transpose()?,
        work,
        tasks: tasks.map(|tasks| tasks.resident),
        scheduling,
    })
}
