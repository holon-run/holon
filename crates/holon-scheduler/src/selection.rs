use holon_domain::{AgentStatus, WorkItemRecord, WorkItemSchedulingState, WorkReactivationMode};
use serde::{Deserialize, Serialize};

use crate::SchedulerFacts;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutonomousContinuationCandidate {
    pub work_item_id: String,
    pub work_item_revision: u64,
    pub work_item_generation: Option<u64>,
    pub reactivation_mode: WorkReactivationMode,
}

impl AutonomousContinuationCandidate {
    fn from_work_item(
        work_item: &WorkItemRecord,
        work_item_generation: Option<u64>,
        reactivation_mode: WorkReactivationMode,
    ) -> Self {
        Self {
            work_item_id: work_item.id.clone(),
            work_item_revision: work_item.revision,
            work_item_generation,
            reactivation_mode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousContinuationSnapshotIdentity {
    pub agent_id: String,
    pub status: AgentStatus,
    pub queue_len: usize,
    pub active_run_id: Option<String>,
    pub candidates: Vec<AutonomousContinuationCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousContinuationSelectionContext {
    pub snapshot_identity: AutonomousContinuationSnapshotIdentity,
    pub candidates: Vec<AutonomousContinuationCandidate>,
    pub baseline: AutonomousContinuationCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousContinuationProposal {
    pub snapshot_identity: AutonomousContinuationSnapshotIdentity,
    pub candidate: AutonomousContinuationCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemanticCandidateSelectionHookResult {
    Propose(AutonomousContinuationProposal),
    Abstain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticCandidateSelectionHookErrorKind {
    Unknown,
    Timeout,
    Cancelled,
    ResourceExhausted,
    ProviderError,
    MalformedResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticCandidateSelectionHookError {
    pub kind: SemanticCandidateSelectionHookErrorKind,
}

impl SemanticCandidateSelectionHookError {
    pub const fn unknown() -> Self {
        Self {
            kind: SemanticCandidateSelectionHookErrorKind::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutonomousContinuationFallbackReason {
    HookUnavailable,
    HookError,
    Timeout,
    Cancelled,
    ResourceExhausted,
    ProviderError,
    MalformedResponse,
    Abstain,
    InvalidProposal,
    StaleSnapshot,
}

impl AutonomousContinuationFallbackReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HookUnavailable => "hook_unavailable",
            Self::HookError => "hook_error",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::ResourceExhausted => "resource_exhausted",
            Self::ProviderError => "provider_error",
            Self::MalformedResponse => "malformed_response",
            Self::Abstain => "abstain",
            Self::InvalidProposal => "invalid_proposal",
            Self::StaleSnapshot => "stale_snapshot",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousContinuationSelection {
    snapshot_identity: AutonomousContinuationSnapshotIdentity,
    candidate: AutonomousContinuationCandidate,
    fallback_reason: Option<AutonomousContinuationFallbackReason>,
}

impl AutonomousContinuationSelection {
    pub fn fallback_reason(&self) -> Option<AutonomousContinuationFallbackReason> {
        self.fallback_reason
    }

    pub fn candidate_count(&self) -> usize {
        self.snapshot_identity.candidates.len()
    }
}

fn legal_autonomous_continuation_work_items<'a>(
    projection: &SchedulerFacts<'a, impl Iterator<Item = &'a WorkItemRecord> + Clone>,
) -> impl Iterator<Item = (&'a WorkItemRecord, WorkReactivationMode, Option<u64>)> {
    let activation = projection.activation;
    let current = projection
        .current_work_item
        .filter(|_| {
            projection.current_work_item_scheduling_state == Some(WorkItemSchedulingState::Runnable)
        })
        .filter(move |work_item| activation.execution_authorizes_autonomous(work_item))
        .map(move |work_item| {
            (
                work_item,
                WorkReactivationMode::ContinueActive,
                activation.autonomous_execution_generation(work_item),
            )
        });
    current.into_iter().chain(
        projection
            .queued_runnable_work_items
            .clone()
            .filter(move |work_item| activation.execution_authorizes_autonomous(work_item))
            .map(move |work_item| {
                (
                    work_item,
                    WorkReactivationMode::ActivateQueued,
                    activation.autonomous_execution_generation(work_item),
                )
            }),
    )
}

pub fn baseline_autonomous_continuation_work_item<'a>(
    projection: &SchedulerFacts<'a, impl Iterator<Item = &'a WorkItemRecord> + Clone>,
) -> Option<(&'a WorkItemRecord, WorkReactivationMode, Option<u64>)> {
    legal_autonomous_continuation_work_items(projection).next()
}

fn legal_autonomous_continuation_candidates<'a>(
    projection: &SchedulerFacts<'a, impl Iterator<Item = &'a WorkItemRecord> + Clone>,
) -> Vec<AutonomousContinuationCandidate> {
    legal_autonomous_continuation_work_items(projection)
        .map(|(work_item, mode, generation)| {
            AutonomousContinuationCandidate::from_work_item(work_item, generation, mode)
        })
        .collect()
}

pub fn autonomous_continuation_context<'a>(
    projection: &SchedulerFacts<'a, impl Iterator<Item = &'a WorkItemRecord> + Clone>,
) -> Option<AutonomousContinuationSelectionContext> {
    let candidates = legal_autonomous_continuation_candidates(projection);
    let baseline = candidates.first()?.clone();
    Some(AutonomousContinuationSelectionContext {
        snapshot_identity: AutonomousContinuationSnapshotIdentity {
            agent_id: projection.agent_id.to_owned(),
            status: projection.status.clone(),
            queue_len: projection.queue_len,
            active_run_id: projection.active_run_id.map(str::to_owned),
            candidates: candidates.clone(),
        },
        candidates,
        baseline,
    })
}

/// Validate an advisory selection against the captured candidate set.
pub fn finish_autonomous_selection(
    context: AutonomousContinuationSelectionContext,
    hook_result: Option<
        Result<SemanticCandidateSelectionHookResult, SemanticCandidateSelectionHookError>,
    >,
) -> AutonomousContinuationSelection {
    use AutonomousContinuationFallbackReason as Fallback;

    let chosen = if context.candidates.len() == 1 {
        Ok(context.baseline.clone())
    } else {
        match hook_result {
            None => Err(Fallback::HookUnavailable),
            Some(Ok(SemanticCandidateSelectionHookResult::Propose(proposal))) => {
                if proposal.snapshot_identity != context.snapshot_identity {
                    Err(Fallback::StaleSnapshot)
                } else if !context.candidates.contains(&proposal.candidate) {
                    Err(Fallback::InvalidProposal)
                } else {
                    Ok(proposal.candidate)
                }
            }
            Some(Ok(SemanticCandidateSelectionHookResult::Abstain)) => Err(Fallback::Abstain),
            Some(Err(error)) => Err(fallback_reason_for_hook_error(error.kind)),
        }
    };
    let (candidate, fallback_reason) = match chosen {
        Ok(candidate) => (candidate, None),
        Err(reason) => (context.baseline, Some(reason)),
    };
    AutonomousContinuationSelection {
        snapshot_identity: context.snapshot_identity,
        candidate,
        fallback_reason,
    }
}

fn fallback_reason_for_hook_error(
    kind: SemanticCandidateSelectionHookErrorKind,
) -> AutonomousContinuationFallbackReason {
    match kind {
        SemanticCandidateSelectionHookErrorKind::Unknown => {
            AutonomousContinuationFallbackReason::HookError
        }
        SemanticCandidateSelectionHookErrorKind::Timeout => {
            AutonomousContinuationFallbackReason::Timeout
        }
        SemanticCandidateSelectionHookErrorKind::Cancelled => {
            AutonomousContinuationFallbackReason::Cancelled
        }
        SemanticCandidateSelectionHookErrorKind::ResourceExhausted => {
            AutonomousContinuationFallbackReason::ResourceExhausted
        }
        SemanticCandidateSelectionHookErrorKind::ProviderError => {
            AutonomousContinuationFallbackReason::ProviderError
        }
        SemanticCandidateSelectionHookErrorKind::MalformedResponse => {
            AutonomousContinuationFallbackReason::MalformedResponse
        }
    }
}

pub fn resolve_autonomous_continuation_work_item<'a>(
    projection: &SchedulerFacts<'a, impl Iterator<Item = &'a WorkItemRecord> + Clone>,
    selection: &AutonomousContinuationSelection,
) -> Option<(&'a WorkItemRecord, WorkReactivationMode, Option<u64>)> {
    let current_snapshot = autonomous_continuation_context(projection)?.snapshot_identity;
    if current_snapshot != selection.snapshot_identity {
        return None;
    }
    match selection.candidate.reactivation_mode {
        WorkReactivationMode::ContinueActive => projection
            .current_work_item
            .filter(|work_item| {
                work_item.id == selection.candidate.work_item_id
                    && work_item.revision == selection.candidate.work_item_revision
            })
            .map(|work_item| {
                (
                    work_item,
                    WorkReactivationMode::ContinueActive,
                    selection.candidate.work_item_generation,
                )
            }),
        WorkReactivationMode::ActivateQueued => projection
            .queued_runnable_work_items
            .clone()
            .find(|work_item| {
                work_item.id == selection.candidate.work_item_id
                    && work_item.revision == selection.candidate.work_item_revision
            })
            .map(|work_item| {
                (
                    work_item,
                    WorkReactivationMode::ActivateQueued,
                    selection.candidate.work_item_generation,
                )
            }),
    }
}
