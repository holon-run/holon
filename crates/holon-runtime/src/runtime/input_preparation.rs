//! Explicit preparation at an owner boundary. Ordinary readers never call SQL.

use std::sync::Arc;

use anyhow::{ensure, Context, Result};

use super::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    mutation_owner::{MutationReservation, PublicationToken},
    resident_input_evidence::{InputEvidenceReadError, InputEvidenceScope, ResidentInputEvidence},
    resident_state::{AgentSnapshot, ResidentEpisodes},
};
use crate::{
    queue::RuntimeQueue,
    runtime_db::{
        context_inputs::ContextScopeFacts, input_evidence_snapshot::InputEvidenceLoadRequest,
        RuntimeDb,
    },
    types::AgentState,
};

/// These causes belong to the caller's explicit owner transition. A missing
/// key/window is a preparation need, never authority for an ordinary read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputPreparationCause {
    ValidatedRecovery,
    OwnerChange,
    CoverageMiss,
    ExistingAdmissionCleanup,
}

impl InputPreparationCause {
    pub(crate) fn read_label(self) -> &'static str {
        match self {
            Self::ValidatedRecovery => "input_preparation.validated_recovery",
            Self::OwnerChange => "input_preparation.owner_change",
            Self::CoverageMiss => "input_preparation.coverage_miss",
            Self::ExistingAdmissionCleanup => "input_preparation.existing_admission_cleanup",
        }
    }

    pub(crate) fn attribution_source(
        self,
    ) -> crate::runtime_db::input_evidence_snapshot::InputPreparationSource {
        match self {
            Self::ValidatedRecovery => {
                crate::runtime_db::input_evidence_snapshot::InputPreparationSource::ValidatedRecovery
            }
            Self::OwnerChange => {
                crate::runtime_db::input_evidence_snapshot::InputPreparationSource::OwnerChange
            }
            Self::CoverageMiss => {
                crate::runtime_db::input_evidence_snapshot::InputPreparationSource::CoverageMiss
            }
            Self::ExistingAdmissionCleanup => {
                crate::runtime_db::input_evidence_snapshot::InputPreparationSource::Generic
            }
        }
    }
}

pub(crate) struct PreparedInputDomains {
    pub original_token: PublicationToken,
    pub facts: ContextScopeFacts,
    pub state: Arc<AgentState>,
    pub episodes: Arc<ResidentEpisodes>,
    pub inputs: Arc<ResidentInputEvidence>,
    pub current: Option<Arc<crate::runtime_db::current_read_writes::CommittedCurrentWrites>>,
    pub scheduling: Arc<super::resident_scheduling::ResidentSchedulingDomain>,
    pub queue: RuntimeQueue,
    pub queue_posture: crate::queue::QueuePostureFacts,
}

pub(crate) enum InputPreparation {
    AlreadyPrepared,
    Prepared(PreparedInputDomains),
}

/// No new owner, scheduler, canonical business commit or recovery ticket is
/// created. Call only after every original known/unknown group is reconciled.
/// The caller must keep this same reservation through its short install and
/// publish step, preserving original run handles and other resident domains.
#[cfg(test)]
pub(crate) fn prepare_reserved_input_domains(
    db: &RuntimeDb,
    reservation: &MutationReservation,
    published: &AgentSnapshot,
    cause: InputPreparationCause,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
) -> Result<InputPreparation> {
    prepare_reserved_input_domains_with_scheduling(
        db,
        reservation,
        published,
        || Ok(cause),
        request,
        recent_episode_limit,
        budget,
        &super::resident_scheduling::SchedulingCaptureRequest::current(),
        None,
    )
}

pub(crate) fn prepare_reserved_input_domains_with_scheduling(
    db: &RuntimeDb,
    reservation: &MutationReservation,
    published: &AgentSnapshot,
    resolve_cause: impl FnOnce() -> Result<InputPreparationCause>,
    request: &InputEvidenceLoadRequest,
    recent_episode_limit: usize,
    budget: &InputEvidenceBudgetLedger,
    scheduling: &super::resident_scheduling::SchedulingCaptureRequest,
    current: Option<&super::current_queries::CurrentRoles>,
) -> Result<InputPreparation> {
    let scope = InputEvidenceScope {
        agent_id: reservation.agent_id().to_owned(),
        identity_incarnation: reservation.identity_incarnation(),
    };
    validate_ready_root(reservation, published, &scope)?;
    let current_ready = match current {
        None => true,
        Some(roles) => {
            ensure!(
                roles.ledger().same_ledger(budget),
                "Current preparation ledger differs"
            );
            roles.validate(&scope, published.token.owner_epoch, roles.selection())?;
            match published
                .current
                .as_ref()
                .and_then(|writes| writes.query.as_ref())
            {
                None => false,
                Some(query) => {
                    query.validate_binding(&scope, budget)?;
                    query.selection.covers(roles.selection())
                }
            }
        }
    };
    let scheduling_ready = published
        .scheduling
        .as_ref()
        .map(|domain| {
            ensure!(
                domain.scope() == &scope,
                "published Scheduling scope differs"
            );
            domain.validate_capture_request(scheduling)
        })
        .transpose();
    let scheduling_ready = match scheduling_ready {
        Ok(Some(())) => true,
        Ok(None) => false,
        Err(error)
            if error
                .downcast_ref::<super::resident_scheduling::SchedulingReadError>()
                .is_some() =>
        {
            false
        }
        Err(error) => return Err(error),
    };
    if scheduling_ready && current_ready {
        if let Some(inputs) = &published.input_evidence {
            ensure!(inputs.belongs_to(&scope), "published input scope differs");
            let ready = inputs
                .preparation_request_is_covered(request)
                .and_then(|covered| {
                    if covered {
                        Ok(())
                    } else {
                        inputs.validate_prepared_request(request)
                    }
                });
            match ready {
                Ok(()) => {
                    if let Some(episodes) = &published.episodes {
                        ensure!(
                            episodes.belongs_to(&scope.agent_id, scope.identity_incarnation),
                            "published Episode scope differs"
                        );
                        if episodes.selected(recent_episode_limit).is_ok() {
                            db.clear_input_preparation_failure(&scope);
                            return Ok(InputPreparation::AlreadyPrepared);
                        }
                    }
                }
                Err(error)
                    if error.downcast_ref::<InputEvidenceReadError>().is_some()
                        || error
                            .downcast_ref::<super::resident_input_evidence::InputQueryError>()
                            .is_some() =>
                {
                    #[cfg(test)]
                    eprintln!(
                        "input preparation reload: agent={} readiness={error:#}",
                        scope.agent_id
                    );
                }
                Err(error) => return Err(error),
            }
        }
    }
    // Covered requests need only the held publication. Resolve the durable
    // lifecycle policy once a miss requires an actual preparation read.
    let cause = resolve_cause()?;
    #[cfg(test)]
    eprintln!(
        "input preparation reload: agent={} cause={cause:?} scheduling_ready={scheduling_ready} current_ready={current_ready} inputs_present={}",
        scope.agent_id,
        published.input_evidence.is_some()
    );
    let current_query = |tx: &rusqlite::Transaction<'_>| {
        current
            .map(|roles| {
                let _timer = crate::diagnostics::attribution::INPUT_PREPARE_CURRENT.start();
                let query = crate::runtime_db::current_query::prepare(
                    tx,
                    &scope,
                    Some(roles.selection()),
                    budget,
                    (request.byte_limit, request.record_limit),
                )?;
                Ok::<_, anyhow::Error>(Arc::new(
                    crate::runtime_db::current_read_writes::CommittedCurrentWrites::prepared_query(
                        query,
                    ),
                ))
            })
            .transpose()
    };
    let liveness = if cause == InputPreparationCause::ExistingAdmissionCleanup {
        super::versioned_domain::ScopeLiveness::ActiveOrDeletingRecovery
    } else {
        super::versioned_domain::ScopeLiveness::ActiveOnly
    };
    let can_use_incremental_base = cause == InputPreparationCause::CoverageMiss
        && published.token.owner_epoch == reservation.owner_epoch()
        && published
            .input_evidence
            .as_ref()
            .is_some_and(|inputs| inputs.belongs_to(&scope));
    let read = || {
        let _span = tracing::info_span!("input_preparation_read", agent_id=%scope.agent_id,
            identity_incarnation=scope.identity_incarnation, ?cause)
        .entered();
        let started = std::time::Instant::now();
        let result = db.read_for_preparation_labelled(cause.read_label(), |tx| {
            let prepared = if can_use_incremental_base {
                crate::runtime_db::input_preparation::load_incremental_input_with_scheduling_for_source_tx(
                    tx,
                    &scope,
                    &published.state,
                    published.input_evidence.as_deref(),
                    published.episodes.as_deref(),
                    scheduling_ready.then_some(()).and(published.scheduling.as_ref()),
                    request,
                    recent_episode_limit,
                    budget,
                    scheduling,
                    liveness,
                    cause.attribution_source(),
                )?
            } else {
                crate::runtime_db::input_preparation::load_input_with_scheduling_for_source_tx(
                    tx,
                    &scope,
                    &published.state,
                    request,
                    recent_episode_limit,
                    budget,
                    scheduling,
                    liveness,
                    cause.attribution_source(),
                )?
            };
            Ok((prepared, current_query(tx)?))
        });
        tracing::trace!(
            agent_id = %scope.agent_id,
            elapsed_us = started.elapsed().as_micros(),
            success = result.is_ok(),
            "input preparation reader finished"
        );
        result
    };
    let mut loaded = read();
    if loaded
        .as_ref()
        .err()
        .is_some_and(scheduling_coverage_missing)
    {
        if let Err(error) = db.transaction_with_context(
            crate::runtime_db::write_queue::RuntimeDbWriteContext::sync(
                "runtime_db.input_preparation",
                "scheduling_qualification",
            ),
            |tx| {
                crate::runtime_db::input_preparation::prepare_scheduling_for_input_tx(
                    tx,
                    &scope,
                    &published.state,
                    request,
                    budget,
                    scheduling,
                    liveness,
                )
            },
        ) {
            if let Some(failure) =
                crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_preparation_error(
                    &error,
                    crate::runtime_db::input_evidence_snapshot::InputPreparationFailureKind::StorageWrite,
                    Some("runtime_db.input_preparation.scheduling_qualification"),
                    chrono::Utc::now(),
                )
            {
                db.record_input_preparation_failure(&scope, failure);
            }
            return Err(error);
        }
        loaded = read();
    }
    let (prepared, current) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            if let Some(failure) =
                crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_preparation_error(
                    &error,
                    crate::runtime_db::input_evidence_snapshot::InputPreparationFailureKind::StorageRead,
                    Some(cause.read_label()),
                    chrono::Utc::now(),
                )
            {
                db.record_input_preparation_failure(&scope, failure);
            }
            return Err(error);
        }
    };
    // Sidecar preparation is idempotent and cannot change canonical facts.
    // A failed/indeterminate transaction leaves the old published root intact;
    // it does not resolve a business family's unknown ticket.
    validate_ready_root(reservation, published, &scope)?;
    db.clear_input_preparation_failure(&scope);
    let inputs = Arc::new(
        prepared
            .inputs
            .with_budget(budget.clone())?
            .with_owner_epoch(reservation.owner_epoch()),
    );
    let queue = prepared
        .queue
        .ok_or_else(|| anyhow::anyhow!("owner input read did not return queue membership"))?;
    tracing::debug!(agent_id=%scope.agent_id, incarnation=scope.identity_incarnation,
        owner_epoch=published.token.owner_epoch, generation=published.token.generation,
        ?cause, "prepared input domains at explicit owner boundary");
    Ok(InputPreparation::Prepared(PreparedInputDomains {
        queue_posture: prepared.queue_posture,
        original_token: published.token,
        facts: prepared.facts,
        state: published.state.clone(),
        episodes: Arc::new(prepared.episodes),
        inputs,
        current,
        scheduling: prepared.scheduling,
        queue,
    }))
}

/// Window hydration stays read-only for Input qualification (#4707); only a
/// missing Scheduling live window materializes once before re-reading.
pub(super) fn read_owner_input<T>(
    db: &RuntimeDb,
    scope: &InputEvidenceScope,
    state: &AgentState,
    liveness: super::versioned_domain::ScopeLiveness,
    mut observe: impl FnMut(&rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let mut loaded =
        db.read_for_preparation_labelled("input_preparation.read_owner_input", &mut observe);
    if loaded
        .as_ref()
        .err()
        .is_some_and(scheduling_coverage_missing)
    {
        db.transaction_with_context(
            crate::runtime_db::write_queue::RuntimeDbWriteContext::sync(
                "runtime_db.input_preparation",
                "scheduling_qualification",
            ),
            |tx| {
                crate::runtime_db::input_preparation::prepare_scheduling_scope_for_read_tx(
                    tx, scope, state, liveness,
                )
            },
        )?;
        loaded =
            db.read_for_preparation_labelled("input_preparation.read_owner_input", &mut observe);
    }
    loaded
}

fn scheduling_coverage_missing(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<super::resident_scheduling::SchedulingReadError>(),
        Some(super::resident_scheduling::SchedulingReadError::IncompleteLive)
    )
}

fn validate_ready_root(
    reservation: &MutationReservation,
    published: &AgentSnapshot,
    scope: &InputEvidenceScope,
) -> Result<()> {
    let current = reservation
        .capture_ready_snapshot()?
        .context("input preparation requires an already published State root")?;
    ensure!(
        current.token == published.token
            && current.state == published.state
            && current.state.id == scope.agent_id
            && current.token.identity_incarnation == scope.identity_incarnation
            && current.token.owner_epoch == reservation.owner_epoch(),
        "input preparation reservation/publication generation differs"
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "input_preparation_tests.rs"]
mod tests;
