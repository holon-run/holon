use super::*;

#[test]
fn replaced_owner_stops_the_monitor() {
    let error = anyhow::Error::new(MutationOwnerError::Replaced);
    assert_eq!(
        MessageWaitMonitorFailure::classify(&error),
        MessageWaitMonitorFailure::OwnerReplaced
    );
    let contexted = error.context("message wait result commit");
    assert_eq!(
        MessageWaitMonitorFailure::classify(&contexted),
        MessageWaitMonitorFailure::OwnerReplaced
    );
}

#[test]
fn withdrawn_task_record_stops_the_monitor() {
    let error: anyhow::Error = RuntimeError::not_found("task_not_found", "task gone").into();
    assert_eq!(
        MessageWaitMonitorFailure::classify(&error),
        MessageWaitMonitorFailure::TaskWithdrawn
    );
}

#[test]
fn canonical_change_stops_the_monitor() {
    let error: anyhow::Error = TaskSnapshotError::RetiredScope.into();
    assert_eq!(
        MessageWaitMonitorFailure::classify(&error),
        MessageWaitMonitorFailure::CanonicalChanged
    );
}

#[test]
fn transient_and_unknown_failures_stay_retryable() {
    let busy = anyhow::Error::new(MutationOwnerError::Busy);
    assert_eq!(
        MessageWaitMonitorFailure::classify(&busy),
        MessageWaitMonitorFailure::Retryable
    );
    let unknown = anyhow::anyhow!("message wait outcome belongs to another route");
    assert_eq!(
        MessageWaitMonitorFailure::classify(&unknown),
        MessageWaitMonitorFailure::Retryable
    );
    let preparation: anyhow::Error = TaskSnapshotError::CoverageNeedsPreparation.into();
    assert_eq!(
        MessageWaitMonitorFailure::classify(&preparation),
        MessageWaitMonitorFailure::Retryable
    );
}

#[test]
fn retry_backoff_starts_on_first_failure() {
    let start = Instant::now();
    let mut retry = MessageWaitMonitorRetry::new();
    let mut delays = Vec::new();
    let mut now = start;
    while let Some(delay) = retry.next_delay(now) {
        delays.push(delay);
        now += delay;
        assert!(delays.len() < 10_000, "retry budget must expire");
    }
    assert_eq!(delays[0], RETRY_MIN_DELAY);
    assert_eq!(delays[1], RETRY_MIN_DELAY * 2);
    assert!(delays.iter().all(|delay| *delay <= RETRY_MAX_DELAY));
    assert!(delays.contains(&RETRY_MAX_DELAY));
    assert!(now >= start + RETRY_BUDGET);
    assert_eq!(retry.next_delay(now), None);
}

#[test]
fn retry_budget_ignores_time_spent_waiting_healthy() {
    // A monitor can wait for a reply for longer than the whole budget. Its
    // first failure must still get a full retry window instead of failing
    // the durable wait immediately.
    let mut retry = MessageWaitMonitorRetry::new();
    let late = Instant::now() + RETRY_BUDGET * 4;
    assert_eq!(retry.next_delay(late), Some(RETRY_MIN_DELAY));
    assert_eq!(
        retry.next_delay(late + RETRY_MIN_DELAY),
        Some(RETRY_MIN_DELAY * 2)
    );
    let deadline = late + RETRY_BUDGET;
    assert_eq!(retry.next_delay(deadline), None);
}
