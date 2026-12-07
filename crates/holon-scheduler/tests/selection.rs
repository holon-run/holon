mod support;

use std::{collections::HashMap, slice::Iter};

use holon_domain::{WorkItemRecord, WorkItemSchedulingState, WorkItemState, WorkReactivationMode};
use holon_scheduler::{
    activation::CanonicalWorkExecutionState,
    selection::{
        autonomous_continuation_context, finish_autonomous_selection,
        resolve_autonomous_continuation_work_item, AutonomousContinuationFallbackReason,
        AutonomousContinuationProposal, SemanticCandidateSelectionHookError,
        SemanticCandidateSelectionHookErrorKind, SemanticCandidateSelectionHookResult,
    },
    SchedulerFacts,
};

use support::facts;

struct TestWork {
    current: WorkItemRecord,
    queued: Vec<WorkItemRecord>,
    states: HashMap<String, CanonicalWorkExecutionState>,
}

impl TestWork {
    fn new() -> Self {
        let mut current = WorkItemRecord::new("default", "current", WorkItemState::Open);
        current.id = "work-current".into();
        let mut queued = WorkItemRecord::new("default", "queued", WorkItemState::Open);
        queued.id = "work-queued".into();
        let states = [&current, &queued]
            .into_iter()
            .map(|work| {
                (
                    work.id.clone(),
                    CanonicalWorkExecutionState::Runnable {
                        source_revision: work.revision,
                        generation: 1,
                    },
                )
            })
            .collect();
        Self {
            current,
            queued: vec![queued],
            states,
        }
    }

    fn observation(&self) -> SchedulerFacts<'_, Iter<'_, WorkItemRecord>> {
        let mut observation = facts(&self.queued);
        observation.current_work_item = Some(&self.current);
        observation.current_work_item_scheduling_state = Some(WorkItemSchedulingState::Runnable);
        observation.activation.canonical_work_states = Some(&self.states);
        observation
    }
}

#[test]
fn hook_errors_keep_the_baseline_and_stable_audit_reasons() {
    use SemanticCandidateSelectionHookErrorKind as Error;
    let work = TestWork::new();
    let observation = work.observation();
    for (kind, label) in [
        (Error::Unknown, "hook_error"),
        (Error::Timeout, "timeout"),
        (Error::Cancelled, "cancelled"),
        (Error::ResourceExhausted, "resource_exhausted"),
        (Error::ProviderError, "provider_error"),
        (Error::MalformedResponse, "malformed_response"),
    ] {
        let context = autonomous_continuation_context(&observation).unwrap();
        let result = finish_autonomous_selection(
            context,
            Some(Err(SemanticCandidateSelectionHookError { kind })),
        );
        assert_eq!(
            result.fallback_reason().map(|reason| reason.as_str()),
            Some(label)
        );
        let (item, mode, _) =
            resolve_autonomous_continuation_work_item(&observation, &result).unwrap();
        assert_eq!(item.id, "work-current");
        assert_eq!(mode, WorkReactivationMode::ContinueActive);
    }
}

#[test]
fn proposals_for_unknown_candidates_and_stale_snapshots_fall_back() {
    let work = TestWork::new();
    let observation = work.observation();
    for expected in [
        AutonomousContinuationFallbackReason::InvalidProposal,
        AutonomousContinuationFallbackReason::StaleSnapshot,
    ] {
        let context = autonomous_continuation_context(&observation).unwrap();
        let mut proposal = AutonomousContinuationProposal {
            snapshot_identity: context.snapshot_identity.clone(),
            candidate: context.candidates[1].clone(),
        };
        match expected {
            AutonomousContinuationFallbackReason::InvalidProposal => {
                proposal.candidate.work_item_id = "work-unknown".into();
            }
            AutonomousContinuationFallbackReason::StaleSnapshot => {
                proposal.snapshot_identity.queue_len += 1;
            }
            _ => unreachable!(),
        }
        let result = finish_autonomous_selection(
            context,
            Some(Ok(SemanticCandidateSelectionHookResult::Propose(proposal))),
        );
        assert_eq!(result.fallback_reason(), Some(expected));
        let (item, mode, _) =
            resolve_autonomous_continuation_work_item(&observation, &result).unwrap();
        assert_eq!(item.id, "work-current");
        assert_eq!(mode, WorkReactivationMode::ContinueActive);
    }
}

#[test]
fn resolving_a_selection_checks_the_current_snapshot_revision_and_generation() {
    let mut work = TestWork::new();
    let observation = work.observation();
    let context = autonomous_continuation_context(&observation).unwrap();
    let proposal = AutonomousContinuationProposal {
        snapshot_identity: context.snapshot_identity.clone(),
        candidate: context.baseline.clone(),
    };
    let selected = finish_autonomous_selection(
        context,
        Some(Ok(SemanticCandidateSelectionHookResult::Propose(proposal))),
    );
    assert!(resolve_autonomous_continuation_work_item(&observation, &selected).is_some());

    let mut stale = work.observation();
    stale.active_run_id = Some("run-stale");
    assert!(resolve_autonomous_continuation_work_item(&stale, &selected).is_none());
    work.current.revision += 1;
    assert!(resolve_autonomous_continuation_work_item(&work.observation(), &selected).is_none());
    work.current.revision -= 1;
    work.states.insert(
        "work-current".into(),
        CanonicalWorkExecutionState::Runnable {
            source_revision: work.current.revision,
            generation: u64::MAX,
        },
    );
    assert!(resolve_autonomous_continuation_work_item(&work.observation(), &selected).is_none());
}
