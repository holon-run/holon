//! Focused receipt recovery for the complete atomic Control family.

use std::sync::Arc;

use anyhow::{ensure, Result};

use super::{
    mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation},
    mutation_witness::MutationWitnessFamily,
    state_mutation::{RuntimeMutationFacts, SavedControlCancellation},
    CurrentRunAbortHandle, RuntimeHandle,
};
use crate::runtime_db::{control_transition::ControlRecoveryObservation, RuntimeDb};

struct ControlResolution {
    known: Option<KnownCommit>,
    cancellation: Option<SavedControlCancellation>,
}

fn resolve_control_recovery_with_run(
    db: &RuntimeDb,
    reservations: &mut [MutationReservation],
    recent_episode_limit: usize,
    budget: &super::input_evidence_budget::InputEvidenceBudgetLedger,
    original_run: Option<CurrentRunAbortHandle>,
    task_queries: Option<&super::task_queries::TaskRecoveryQueries>,
) -> Result<Option<ControlResolution>> {
    if reservations.len() != 1 {
        return Ok(None);
    }
    let Some(recovery) = reservations[0].recovery()? else {
        return Ok(None);
    };
    if recovery.known.is_some() {
        return Ok(None);
    }
    let Some(witness) = recovery.witness.as_ref() else {
        return Ok(None);
    };
    if !witness.original_attempt_finished() {
        return Ok(None);
    }
    let MutationWitnessFamily::Control {
        key,
        invocation,
        command_digest,
    } = witness.family()
    else {
        return Ok(None);
    };
    ensure!(
        witness.operation_id() == recovery.key.operation_id
            && witness.owner()
                == (
                    reservations[0].agent_id(),
                    reservations[0].identity_incarnation()
                )
            && key.agent_id == recovery.key.agent_id
            && key.identity_incarnation == recovery.key.identity_incarnation,
        "Control recovery witness differs from its original owner ticket"
    );
    let owner_epoch = witness
        .control_owner_epoch()
        .ok_or_else(|| anyhow::anyhow!("Control original owner epoch missing"))?;
    let cancellation = witness
        .control_cancellation()
        .map(|facts| SavedControlCancellation {
            key: key.clone(),
            digest: command_digest.clone(),
            owner_epoch,
            facts,
        });
    let limits = budget.limits();
    let input_request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: Default::default(),
        interrupted_sources: Default::default(),
        selected_completion_brief_ids: Default::default(),
        record_limit: usize::try_from(limits.record_limit)?,
        byte_limit: usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .ok_or_else(|| anyhow::anyhow!("Control recovery byte limit overflow"))?,
        )?,
    };
    // Positive receipts prepare current State and all three domains in one view.
    let known = match db.load_control_recovery_with_queries(
        key,
        invocation,
        command_digest,
        recent_episode_limit,
        &input_request,
        &super::resident_work::WorkCaptureRequest::current(),
        budget,
        task_queries.and_then(|queries| {
            queries.selection_for_owner(
                &key.agent_id,
                key.identity_incarnation,
                reservations[0].owner_epoch(),
            )
        }),
    )? {
        ControlRecoveryObservation::Absent { obligations } => {
            validate_obligation_receipt(key, None, &obligations)?;
            None
        }
        ControlRecoveryObservation::Current {
            snapshot,
            episodes,
            domains,
            receipt,
            obligations,
            facts,
        } => {
            validate_obligation_receipt(key, receipt.as_ref(), &obligations)?;
            if receipt.is_none() {
                None
            } else {
                let state = Arc::new(snapshot.state);
                ensure!(
                    episodes.belongs_to(&key.agent_id, key.identity_incarnation),
                    "Control recovery Episodes differ from original scope"
                );
                let domains = domains.ok_or_else(|| {
                    anyhow::anyhow!("positive Control recovery omitted current domains")
                })?;
                let runtime = RuntimeMutationFacts::for_control_recovery(
                    owner_epoch,
                    state.clone(),
                    episodes.clone(),
                    domains.clone(),
                    budget,
                    *facts,
                    original_run,
                    cancellation.clone(),
                )?;
                Some(KnownCommit::State {
                    work: Some(domains.work),

                    tasks: Some(domains.tasks),
                    scheduling: Some(domains.scheduling),
                    state,
                    episodes: Some(episodes),
                    scheduler_observer: Some(domains.scheduler_observer),
                    runtime: Some(Arc::new(runtime)),
                })
            }
        }
        ControlRecoveryObservation::Retired {
            current_identity,
            receipt,
            obligations,
        } => {
            validate_obligation_receipt(key, receipt.as_ref(), &obligations)?;
            receipt.map(|_| {
                KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                    identity: current_identity.map(Arc::new),
                    state: None,
                }))
            })
        }
    };
    MutationReservation::resolve_control_unknown(
        reservations,
        &recovery.key,
        witness,
        known.clone(),
    )?;
    Ok(Some(ControlResolution {
        known,
        cancellation,
    }))
}

fn validate_obligation_receipt(
    key: &crate::runtime_db::control_transition::ControlKey,
    receipt: Option<&crate::runtime_db::control_transition::ControlReceipt>,
    obligations: &[crate::runtime_db::control_transition::ControlCancellationObligation],
) -> Result<()> {
    ensure!(
        obligations.iter().all(|obligation| &obligation.key == key),
        "Control recovery obligation scope differs"
    );
    let actual = obligations
        .iter()
        .map(|obligation| &obligation.target.obligation_id)
        .collect::<std::collections::BTreeSet<_>>();
    let expected = receipt
        .into_iter()
        .flat_map(|receipt| receipt.obligation_ids.iter())
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        actual == expected,
        "Control recovery obligations differ from original receipt"
    );
    Ok(())
}

/// Construction has no running resources yet. Normal canonical bootstrap still
/// follows before any admission; pending physical obligations remain explicit.
pub(crate) fn resolve_unloaded_control_recovery(
    db: &RuntimeDb,
    reservations: &mut [MutationReservation],
    recent_episode_limit: usize,
    budget: &super::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<bool> {
    Ok(resolve_control_recovery_with_run(
        db,
        reservations,
        recent_episode_limit,
        budget,
        None,
        None,
    )?
    .is_some())
}

pub(crate) async fn resolve_control_recovery(
    db: &RuntimeDb,
    reservations: &mut [MutationReservation],
    recent_episode_limit: usize,
    runtime: Option<&RuntimeHandle>,
    budget: &super::input_evidence_budget::InputEvidenceBudgetLedger,
) -> Result<bool> {
    if reservations.len() != 1 {
        return Ok(false);
    }
    if reservations[0]
        .recovery()?
        .is_none_or(|recovery| recovery.known.is_some())
    {
        return Ok(false);
    }
    let limits = budget.limits();
    let task_queries = match (runtime, reservations.first()) {
        (Some(runtime), Some(reservation)) => runtime.task_recovery_queries(
            reservation,
            usize::try_from(limits.record_limit)?,
            usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .ok_or_else(|| anyhow::anyhow!("Control live query limit overflow"))?,
            )?,
        )?,
        _ => None,
    };
    let original_run = match runtime {
        Some(runtime) => runtime.inner.agent.lock().await.current_run_abort.clone(),
        None => None,
    };
    let Some(resolution) = resolve_control_recovery_with_run(
        db,
        reservations,
        recent_episode_limit,
        budget,
        original_run,
        task_queries.as_ref(),
    )?
    else {
        return Ok(false);
    };
    if resolution.known.is_none() {
        // Exact absence after the synchronous original attempt ended is the
        // only negative proof that releases this retained local preparation.
        if let (Some(runtime), Some(saved)) = (runtime, resolution.cancellation) {
            runtime.inner.control_cancellations.release_prepared(
                &saved.key,
                &saved.digest,
                saved.owner_epoch,
            )?;
        }
    }
    Ok(true)
}

#[cfg(any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a"))]
#[cfg(test)]
mod tests;
