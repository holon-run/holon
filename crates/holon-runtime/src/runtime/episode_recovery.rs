//! Receipt-based recovery for the Episode mutation family.
//!
//! Callers retain the complete reservation set, install saved
//! known facts, then reconcile it. This helper neither publishes nor replays SQL.

use std::sync::Arc;

use anyhow::{ensure, Context, Result};

use super::{
    mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation, StateReadFacts},
    mutation_witness::MutationWitnessFamily,
    resident_state::ResidentEpisodes,
    RuntimeHandle,
};
use crate::runtime_db::{
    episode_memory::{EpisodeMemoryInvocation, EpisodeMemoryKey},
    episode_snapshot::{EpisodeMemoryBootstrapSnapshot, EpisodeMemoryLoadScope},
    RuntimeDb,
};

/// True means the addressed unknown was resolved (known, or proven not committed).
/// Known results remain fenced until the caller installs and reconciles them.
/// False leaves an ineligible/unfinished operation fenced for its own resolver.
pub(crate) fn resolve_episode_recovery(
    db: &RuntimeDb,
    reservations: &mut [MutationReservation],
    recent_limit: usize,
    runtime: Option<&RuntimeHandle>,
) -> Result<bool> {
    let mut resolved = false;
    for reservation in reservations {
        resolved |= resolve_single_episode_recovery(
            db,
            std::slice::from_mut(reservation),
            recent_limit,
            runtime,
        )?;
    }
    Ok(resolved)
}

/// Live domains prepared in the same fresh transaction that resolved a
/// positive Episode receipt. They complete the recovered publication so the
/// owner root keeps State/binding, Task/Work, Scheduling and Input coverage in
/// one cut; consumers never patch incomplete roots on their own.
struct EpisodeRecoveryDomains {
    scheduler_observer: Arc<super::resident_state::SchedulerObserverFacts>,
    work: Arc<super::resident_work::ResidentWorkDomain>,
    tasks: Arc<super::resident_task::ResidentTaskDomain>,
    scheduling: Arc<super::resident_scheduling::ResidentSchedulingDomain>,
    read_facts: StateReadFacts,
}

fn load_episode_recovery_with_domains(
    db: &RuntimeDb,
    runtime: &RuntimeHandle,
    scope: &EpisodeMemoryLoadScope,
    recent_limit: usize,
    witness: (&EpisodeMemoryKey, &str, &EpisodeMemoryInvocation),
    reservation: &MutationReservation,
) -> Result<(
    EpisodeMemoryBootstrapSnapshot,
    Option<EpisodeRecoveryDomains>,
)> {
    let budget = &runtime.inner.input_evidence_budget;
    let limits = budget.limits();
    let record_limit = usize::try_from(limits.record_limit)?;
    let byte_limit = usize::try_from(
        limits
            .history_per_agent_bytes
            .checked_add(limits.pending_per_agent_bytes)
            .context("Episode recovery byte limit overflow")?,
    )?;
    let input_scope = super::resident_input_evidence::InputEvidenceScope {
        agent_id: scope.agent_id.clone(),
        identity_incarnation: scope.identity_incarnation,
    };
    let owner_epoch = reservation.owner_epoch();
    let input_roles = runtime
        .inner
        .input_queries
        .snapshot(&input_scope, owner_epoch, budget)?;
    let task_recovery = runtime.task_recovery_queries(reservation, record_limit, byte_limit)?;
    let task_selection = task_recovery.as_ref().and_then(|queries| {
        queries.selection_for_owner(&scope.agent_id, scope.identity_incarnation, owner_epoch)
    });
    let mut base = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit,
        byte_limit,
    };
    // Replacing Input must not invalidate the scheduler on the recovered root.
    super::scheduler::include_scheduler_brief_window(&mut base.windows);
    if input_roles.selection != super::resident_input_evidence::InputQuerySelection::default() {
        base.query = Some(super::resident_input_evidence::InputQueryRead {
            selection: input_roles.selection.clone(),
            ledger: budget.clone(),
        });
    }
    db.transaction(|tx| {
        let snapshot = crate::runtime_db::episode_snapshot::load_episode_memory_snapshot_in(
            tx,
            scope,
            recent_limit,
            Some(witness),
        )?;
        let EpisodeMemoryBootstrapSnapshot::Current(current) = &snapshot else {
            return Ok((snapshot, None));
        };
        if current.receipt.is_none() {
            // Receipt absence never authorizes body preparation.
            return Ok((snapshot, None));
        }
        let state = current
            .state
            .as_ref()
            .context("committed Episode receipt has no current canonical AgentState")?;
        let mut request = base.clone();
        {
            use super::resident_input_evidence::{
                InputEvidenceFamily as Family, InputEvidenceKey as Key,
            };
            if let Some(turn) = &state.current_turn_id {
                request.mandatory_roots.insert(Key::new(Family::Turn, turn));
            }
            if let Some(binding) = &state.current_execution_binding {
                request
                    .mandatory_roots
                    .insert(Key::new(Family::Turn, &binding.turn_id));
                request
                    .mandatory_roots
                    .insert(Key::new(Family::Message, &binding.source_message_id));
                if let Some(attempt) = &binding.activation_id {
                    request
                        .mandatory_roots
                        .insert(Key::new(Family::Attempt, attempt));
                }
            }
        }
        let mut work = super::resident_work::WorkCaptureRequest::current();
        work.include_live = true;
        if let Some(binding) = &state.current_execution_binding {
            work.required_turn_ids.insert(binding.turn_id.clone());
            work.required_trigger_message_ids
                .insert(binding.source_message_id.clone());
        }
        let tasks = super::resident_task::TaskCaptureRequest::current();
        let prepared = crate::runtime_db::input_preparation::prepare_episode_recovery_domains_tx(
            tx,
            &input_scope,
            state,
            &request,
            recent_limit,
            budget,
            &work,
            &tasks,
            task_selection,
        )?;
        let domains = EpisodeRecoveryDomains {
            read_facts: StateReadFacts {
                queue_posture: Some(prepared.queue_posture),
                scheduler_events: prepared.scheduler_events,
            },
            scheduler_observer: Arc::new(prepared.scheduler_observer),
            work: prepared
                .work
                .context("Episode recovery Work domain is absent")?,
            tasks: prepared
                .tasks
                .context("Episode recovery Task domain is absent")?,
            scheduling: prepared.scheduling,
        };
        Ok((snapshot, Some(domains)))
    })
}

fn resolve_single_episode_recovery(
    db: &RuntimeDb,
    reservations: &mut [MutationReservation],
    recent_limit: usize,
    runtime: Option<&RuntimeHandle>,
) -> Result<bool> {
    let Some(recovery) = reservations[0].recovery()? else {
        return Ok(false);
    };
    if recovery.known.is_some() {
        return Ok(false);
    }
    let Some(witness) = recovery.witness.as_ref() else {
        return Ok(false);
    };
    if !witness.original_attempt_finished() {
        return Ok(false);
    }
    let MutationWitnessFamily::EpisodeMemory {
        key,
        invocation,
        command_digest,
    } = witness.family()
    else {
        return Ok(false);
    };
    ensure!(
        witness.operation_id() == recovery.key.operation_id
            && witness.owner()
                == (
                    reservations[0].agent_id(),
                    reservations[0].identity_incarnation(),
                )
            && key.agent_id == recovery.key.agent_id
            && key.identity_incarnation == recovery.key.identity_incarnation,
        "Episode recovery witness does not match its original owner ticket"
    );

    // One fresh transaction fixes identity, exact digest/invocation receipt,
    // current State, qualified Episode membership and coverage in one cut.
    // Loaded query preparation uses the writer's Immediate transaction; cold
    // recovery remains a Deferred read. Neither is a latest-State ACK query.
    let scope = EpisodeMemoryLoadScope {
        agent_id: key.agent_id.clone(),
        identity_incarnation: key.identity_incarnation,
    };
    let (snapshot, domains) = match runtime {
        // A held runtime completes the recovered publication with the live
        // domains from the same fresh transaction that resolved the receipt.
        Some(runtime) if reservations[0].matches_owner(&runtime.inner.mutation_owner) => {
            load_episode_recovery_with_domains(
                db,
                runtime,
                &scope,
                recent_limit,
                (key, command_digest, invocation),
                &reservations[0],
            )?
        }
        _ => (
            db.load_episode_memory_snapshot(
                &scope,
                recent_limit,
                Some((key, command_digest, invocation)),
            )?,
            None,
        ),
    };
    let committed = match snapshot {
        EpisodeMemoryBootstrapSnapshot::Current(current) => {
            if current.receipt.is_none() {
                None
            } else {
                let state = current
                    .state
                    .context("committed Episode receipt has no current canonical AgentState")?;
                let episodes = ResidentEpisodes::bootstrap(
                    &scope.agent_id,
                    scope.identity_incarnation,
                    recent_limit,
                    !current.has_more,
                    current.episodes,
                )?;
                Some(KnownCommit::State {
                    work: domains.as_ref().map(|domains| domains.work.clone()),
                    tasks: domains.as_ref().map(|domains| domains.tasks.clone()),
                    scheduling: domains.as_ref().map(|domains| domains.scheduling.clone()),
                    state: Arc::new(state),
                    episodes: Some(Arc::new(episodes)),
                    scheduler_observer: domains
                        .as_ref()
                        .map(|domains| domains.scheduler_observer.clone()),
                    runtime: None,
                })
            }
        }
        EpisodeMemoryBootstrapSnapshot::Retired {
            requested_scope,
            current_identity,
            receipt,
        } => {
            ensure!(
                requested_scope == scope,
                "retired Episode recovery scope changed"
            );
            receipt.map(|_| {
                KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                    identity: current_identity.map(Arc::new),
                    // An old scope cannot install either its historical candidate
                    // or the successor incarnation's current State.
                    state: None,
                }))
            })
        }
    };

    // The owner independently validates the same original attempt Arc, finished
    // flag, exact ticket/epoch and complete single-owner group under its gate.
    // Absence clears only that ticket, preserving the old root/generation; it is
    // never a business Applied result. Presence only upgrades unknown to known.
    MutationReservation::resolve_episode_unknown(
        reservations,
        &recovery.key,
        witness,
        committed,
        domains.as_ref().map(|domains| domains.read_facts),
    )?;
    Ok(true)
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
