//! Local dispatch rejection is an execution stop, never provider recovery.

use super::*;
use crate::domain::execution_protocol::{
    eligible_work_item_at_generation, CommandResult, ConversationOutcome, ExecutionOutcome,
    ExecutionOutcomeRecord, ExecutionProtocolCommand, SettleExecution, WorkItemOutcome,
};
use crate::runtime_db::transitions::ExecutionProtocolTransition;
use crate::types::{QueueEntryRecord, TurnRecord};

pub(in crate::runtime) fn local_dispatch_failure_settlement(
    storage: &crate::storage::AppStorage,
    runtime_db: &RuntimeDb,
    record: &QueueEntryRecord,
    terminal_turn: Option<&TurnRecord>,
    attempt: &ExecutionAttempt,
) -> Result<Option<ExecutionProtocolTransition>> {
    let Some(message) = storage.read_message_by_id(&record.message_id)? else {
        return Ok(None);
    };
    let Some(turn) = crate::runtime::canonical_matching_terminal_turn(
        runtime_db,
        record,
        &message,
        attempt,
        terminal_turn,
    )?
    else {
        return Ok(None);
    };
    let Some(_) = turn.runtime_failure.as_ref().filter(|failure| {
        failure.domain == crate::runtime_error::RuntimeErrorDomain::Conflict
            && failure.code == "provider_dispatch_rejected"
            && !failure.retryable
            && turn
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.kind == crate::types::TurnTerminalKind::Aborted)
    }) else {
        return Ok(None);
    };
    let reason = format!("provider_dispatch_rejected:{}", turn.turn_id);
    let predicate = turn
        .runtime_failure
        .as_ref()
        .and_then(|failure| failure.safe_context.get("predicate"))
        .cloned()
        .unwrap_or_else(|| "unknown".into());
    let outcome = match attempt.binding.work_item_id() {
        Some(work_item_id) => {
            let protocol = runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized(&attempt.agent_id)?
                .context("local dispatch stop requires canonical execution state")?;
            ensure!(
                protocol
                    .open_attempt()
                    .is_some_and(|open| open.attempt_id == attempt.attempt_id)
                    && protocol.work_items.get(work_item_id).is_some_and(|work| {
                        eligible_work_item_at_generation(
                            work,
                            attempt.admitted_fences.work_item_generation,
                        )
                    }),
                "local dispatch stop cannot settle a replacement owner"
            );
            ExecutionOutcome::WorkItem(dispatch_rejection_work_item_outcome(
                work_item_id,
                &turn.turn_id,
                &predicate,
                &protocol,
            ))
        }
        None if attempt.binding.is_command() => {
            ExecutionOutcome::Command(CommandResult::Quarantined { reason })
        }
        None => ExecutionOutcome::Conversation(ConversationOutcome::Paused { reason }),
    };
    Ok(Some(ExecutionProtocolTransition {
        bootstrap: None,
        commands: vec![ExecutionProtocolCommand::Settle(SettleExecution {
            outcome: ExecutionOutcomeRecord {
                outcome_id: format!("outcome:message:{}", record.message_id),
                attempt_id: attempt.attempt_id.clone(),
                outcome,
                created_at: record.updated_at.to_rfc3339(),
            },
        })],
    }))
}

/// Bounded automatic re-entry for admission conflicts rejected before any
/// provider IO. The guard fired with zero model cost and zero side effects,
/// so retrying from a fresh snapshot is safe; genuine invariant violations
/// (`AncestryCycle`, `OwnerMissing`, provenance mismatch) never clear and
/// pause instead, mirroring how the same failure pauses a conversation.
pub(in crate::runtime) fn dispatch_rejection_work_item_outcome(
    work_item_id: &str,
    turn_id: &str,
    predicate: &str,
    protocol: &crate::domain::execution_protocol::ExecutionProtocolState,
) -> WorkItemOutcome {
    if matches!(predicate, "CooldownUnsafe" | "CooldownPersistenceFailed") {
        return WorkItemOutcome::Pause {
            reason: format!("needs_attention:{predicate}:{turn_id}"),
        };
    }
    const INVARIANT_VIOLATIONS: [&str; 3] = [
        "AncestryCycle",
        "OwnerMissing",
        "SnapshotProvenanceMismatch",
    ];
    if INVARIANT_VIOLATIONS
        .iter()
        .any(|violation| predicate.contains(violation))
    {
        return WorkItemOutcome::Pause {
            reason: format!("provider_dispatch_rejected_invariant:{predicate}:{turn_id}"),
        };
    }
    let prior_reentries = protocol
        .outcomes
        .values()
        .filter(|outcome| {
            matches!(
                &outcome.outcome,
                ExecutionOutcome::WorkItem(WorkItemOutcome::Reentry { recovery_ref })
                    if recovery_ref.starts_with("provider_dispatch_rejected")
            )
        })
        .filter(|outcome| {
            protocol
                .attempts
                .get(&outcome.attempt_id)
                .is_some_and(|record| record.binding.work_item_id() == Some(work_item_id))
        })
        .count();
    if prior_reentries >= PROVIDER_DISPATCH_REENTRY_LIMIT {
        return WorkItemOutcome::Pause {
            reason: format!(
                "provider_dispatch_rejected_retry_exhausted:{work_item_id}:{prior_reentries}"
            ),
        };
    }
    WorkItemOutcome::Reentry {
        recovery_ref: format!("provider_dispatch_rejected:{turn_id}"),
    }
}

/// How many pre-IO admission re-entries a WorkItem may take before the
/// conflict is surfaced as Paused for explicit blocker clearance. Backoff
/// between attempts comes from the queued-available no-progress policy.
pub(in crate::runtime) const PROVIDER_DISPATCH_REENTRY_LIMIT: usize = 3;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod reentry_tests;
