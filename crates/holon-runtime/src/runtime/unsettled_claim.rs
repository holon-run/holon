use crate::{domain::execution_protocol::ExecutionAttemptState, types::QueueEntryStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsettledClaimFacts {
    pub queue_status: QueueEntryStatus,
    pub attempt_state: ExecutionAttemptState,
    pub terminal_turn_completed: Option<bool>,
    pub replay_fence: ReplayFence,
    pub recovery_of_attempt_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayFence {
    ExactReplayable,
    CurrentCanonicalLifecycle,
    InitialProviderRecovery,
    Revoked,
    Missing,
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnsettledClaimDecision {
    SettleFromTerminal {
        queue_status: QueueEntryStatus,
        reason: &'static str,
    },
    InterruptAndRequeue {
        reason: &'static str,
    },
    InterruptAndQuarantine {
        reason: &'static str,
    },
    QuarantineSettled {
        reason: &'static str,
    },
    NoopAlreadyConverged,
}

pub(crate) fn plan_unsettled_claim(facts: &UnsettledClaimFacts) -> UnsettledClaimDecision {
    if facts.queue_status != QueueEntryStatus::Dequeued {
        return UnsettledClaimDecision::NoopAlreadyConverged;
    }
    if let Some(completed) = facts.terminal_turn_completed {
        return UnsettledClaimDecision::SettleFromTerminal {
            queue_status: if completed {
                QueueEntryStatus::Processed
            } else {
                QueueEntryStatus::Aborted
            },
            reason: "terminal_turn_settlement",
        };
    }
    if facts.attempt_state != ExecutionAttemptState::Open {
        return UnsettledClaimDecision::QuarantineSettled {
            reason: "terminal_attempt_missing_terminal_turn",
        };
    }
    if facts.replay_fence == ReplayFence::Revoked {
        return UnsettledClaimDecision::InterruptAndQuarantine {
            reason: "task_result_wait_cancelled",
        };
    }
    if facts.replay_fence == ReplayFence::Missing {
        return UnsettledClaimDecision::InterruptAndQuarantine {
            reason: "task_result_wait_missing",
        };
    }
    // A cross-message provider edge is not an already-used same-message replay.
    // Only validated initial provider attempts receive this narrow exception.
    if facts.recovery_of_attempt_id.is_some()
        && !matches!(
            facts.replay_fence,
            ReplayFence::CurrentCanonicalLifecycle | ReplayFence::InitialProviderRecovery
        )
    {
        return UnsettledClaimDecision::InterruptAndQuarantine {
            reason: "bounded_replay_exhausted",
        };
    }
    if matches!(
        facts.replay_fence,
        ReplayFence::ExactReplayable
            | ReplayFence::CurrentCanonicalLifecycle
            | ReplayFence::InitialProviderRecovery
    ) {
        return UnsettledClaimDecision::InterruptAndRequeue {
            reason: "exact_fence_replay",
        };
    }
    UnsettledClaimDecision::InterruptAndQuarantine {
        reason: "replay_fence_ambiguous",
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
