use super::*;
use crate::domain::execution_protocol::{
    AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding, ExecutionOrigin,
    ExecutionOutcomeRecord, ExecutionPriority, ExecutionProtocolState, ExecutionProvenance,
    ExecutionSource, ExecutionSourceIdentity, ExecutionTrust,
};

fn settled_work_item_attempt(work_item_id: &str, index: usize) -> ExecutionAttempt {
    ExecutionAttempt {
        input_projection: None,
        attempt_id: format!("attempt-{index}"),
        agent_id: "agent-a".into(),
        source_message_id: Some(format!("message-{index}")),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::WorkItemContinuation {
                work_item_id: work_item_id.into(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::WorkItem {
            work_item_id: work_item_id.into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::System,
            trust: ExecutionTrust::RuntimeInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Settled,
        run_id: None,
        turn_id: Some(format!("turn-{index}")),
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: "2026-11-17T00:00:00Z".into(),
        terminal_at: None,
    }
}

fn protocol_with_reentries(work_item_id: &str, reentries: usize) -> ExecutionProtocolState {
    let mut protocol = ExecutionProtocolState::empty("agent-a");
    for index in 0..reentries {
        let attempt = settled_work_item_attempt(work_item_id, index);
        protocol
            .attempts
            .insert(attempt.attempt_id.clone(), attempt.clone());
        let outcome = ExecutionOutcomeRecord {
            outcome_id: format!("outcome-{index}"),
            attempt_id: attempt.attempt_id.clone(),
            outcome: ExecutionOutcome::WorkItem(WorkItemOutcome::Reentry {
                recovery_ref: format!("provider_dispatch_rejected:turn-{index}"),
            }),
            created_at: "2026-11-17T00:00:00Z".into(),
        };
        protocol
            .outcomes
            .insert(outcome.outcome_id.clone(), outcome);
    }
    protocol
}

#[test]
fn dispatch_rejection_reenters_runnable_below_the_retry_limit() {
    for reentries in 0..PROVIDER_DISPATCH_REENTRY_LIMIT {
        let protocol = protocol_with_reentries("work-a", reentries);
        assert_eq!(
            dispatch_rejection_work_item_outcome(
                "work-a",
                "turn-new",
                "work_item_revision_drift",
                &protocol,
            ),
            WorkItemOutcome::Reentry {
                recovery_ref: "provider_dispatch_rejected:turn-new".into(),
            }
        );
    }
}

#[test]
fn dispatch_rejection_pauses_once_the_retry_limit_is_exhausted() {
    let protocol = protocol_with_reentries("work-a", PROVIDER_DISPATCH_REENTRY_LIMIT);
    assert_eq!(
        dispatch_rejection_work_item_outcome(
            "work-a",
            "turn-new",
            "work_item_revision_drift",
            &protocol,
        ),
        WorkItemOutcome::Pause {
            reason: format!(
                "provider_dispatch_rejected_retry_exhausted:work-a:{}",
                PROVIDER_DISPATCH_REENTRY_LIMIT
            ),
        }
    );
}

#[test]
fn dispatch_rejection_pauses_immediately_for_invariant_violations() {
    for predicate in [
        "AncestryCycle",
        "OwnerMissing",
        "SnapshotProvenanceMismatch",
    ] {
        let protocol = protocol_with_reentries("work-a", 0);
        assert_eq!(
            dispatch_rejection_work_item_outcome("work-a", "turn-new", predicate, &protocol),
            WorkItemOutcome::Pause {
                reason: format!("provider_dispatch_rejected_invariant:{predicate}:turn-new"),
            },
            "invariant violations must never clear by retrying"
        );
    }
}

#[test]
fn reentry_budget_counts_only_this_work_items_rejections() {
    let protocol = protocol_with_reentries("work-b", PROVIDER_DISPATCH_REENTRY_LIMIT);
    assert_eq!(
        dispatch_rejection_work_item_outcome(
            "work-a",
            "turn-new",
            "work_item_revision_drift",
            &protocol,
        ),
        WorkItemOutcome::Reentry {
            recovery_ref: "provider_dispatch_rejected:turn-new".into(),
        },
        "another WorkItem's budget must not consume this one's"
    );
}
