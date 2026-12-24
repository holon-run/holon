use chrono::{TimeZone, Utc};

use super::*;
use crate::runtime_db::input_evidence_snapshot::UnprovableAttemptTurn;
use crate::runtime_error::{describe_runtime_error, RuntimeErrorDomain};

fn scope(agent_id: &str, incarnation: u64) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: incarnation,
    }
}

fn sqlite_error(code: i32, message: &str) -> anyhow::Error {
    anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(code),
        Some(message.to_owned()),
    ))
}

#[test]
fn input_evidence_failure_extracts_sqlite_full_and_accumulates_attempts() {
    let tracker = InputPreparationFailureTracker::default();
    let target = scope("agent-disk-full", 7);
    let err = sqlite_error(rusqlite::ffi::SQLITE_FULL, "database or disk is full");
    let first_at = Utc.with_ymd_and_hms(2026, 12, 24, 16, 55, 0).unwrap();
    let last_at = Utc.with_ymd_and_hms(2026, 12, 24, 16, 59, 0).unwrap();

    for i in 0..185u64 {
        let at = if i == 0 { first_at } else { last_at };
        let failure = InputPreparationFailure::from_storage_write_error(
            &err,
            Some("runtime_db.prepared_input.audit"),
            at,
        )
        .expect("SQLITE_FULL must be captured as storage write failure");
        tracker.record(&target, failure);
    }

    let recorded = tracker.latest(&target).expect("recorded failure");
    assert_eq!(recorded.kind, InputPreparationFailureKind::StorageWrite);
    assert_eq!(recorded.sqlite_code, Some(rusqlite::ffi::SQLITE_FULL));
    assert_eq!(
        recorded.sqlite_extended_code,
        Some(rusqlite::ffi::SQLITE_FULL)
    );
    assert_eq!(
        recorded.operation.as_deref(),
        Some("runtime_db.prepared_input.audit")
    );
    assert!(recorded.retryable);
    assert_eq!(recorded.attempts, 185);
    assert_eq!(recorded.last_failed_at, last_at);

    let snapshot_err = InputEvidenceSnapshotError::unprepared_domain(
        target.clone(),
        "resident input domain",
        Some(recorded),
    );
    let rendered = snapshot_err.to_string();
    assert!(
        rendered.contains(
            "input evidence preparation failed for agent=agent-disk-full scope=incarnation:7"
        ),
        "missing agent/scope prefix: {rendered}"
    );
    assert!(
        rendered.contains("storage write error (sqlite code 13: database or disk is full)"),
        "missing root cause: {rendered}"
    );
    assert!(
        rendered.contains("op=runtime_db.prepared_input.audit"),
        "missing operation: {rendered}"
    );
    assert!(
        rendered.contains("attempts=185, last at 2026-12-24T16:59:00Z"),
        "missing attempts/timestamp: {rendered}"
    );
    assert!(
        !rendered.contains("has not been prepared"),
        "must not fall back to bare not-prepared wording: {rendered}"
    );
}

#[test]
fn input_evidence_failure_extracts_io_error_extended_sqlite_and_certainty() {
    let at = Utc.with_ymd_and_hms(2026, 12, 24, 17, 0, 0).unwrap();

    // Extended SQLite code (SQLITE_BUSY_SNAPSHOT = 517, base = 5).
    let busy_snapshot = sqlite_error(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT, "database is locked");
    let busy_failure = InputPreparationFailure::from_storage_write_error(
        &busy_snapshot,
        Some("runtime_db.prepared_input.queue_claim"),
        at,
    )
    .expect("busy snapshot captured");
    assert_eq!(busy_failure.sqlite_code, Some(rusqlite::ffi::SQLITE_BUSY));
    assert_eq!(
        busy_failure.sqlite_extended_code,
        Some(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT)
    );
    assert!(busy_failure.retryable);
    assert!(
        busy_failure
            .to_string()
            .contains("sqlite code 5/517: database is locked"),
        "unexpected busy display: {busy_failure}"
    );

    // Indeterminate certainty overrides retryability.
    let indeterminate = crate::runtime_db::persistence::mark_persistence_failure(
        sqlite_error(rusqlite::ffi::SQLITE_FULL, "database or disk is full"),
        PersistenceCertainty::Indeterminate,
        crate::runtime_db::persistence::PersistenceFailurePhase::Commit,
        Some("runtime_db.prepared_input.audit".to_string()),
    );
    let indeterminate_failure = InputPreparationFailure::from_storage_write_error(
        &indeterminate,
        Some("runtime_db.prepared_input.audit"),
        at,
    )
    .expect("indeterminate failure captured");
    assert!(!indeterminate_failure.retryable);

    // ENOSPC I/O error is retryable; PermissionDenied is non-retryable.
    let enospc = anyhow::Error::new(std::io::Error::from_raw_os_error(28));
    let enospc_failure =
        InputPreparationFailure::from_storage_write_error(&enospc, None, at).expect("enospc");
    assert_eq!(enospc_failure.kind, InputPreparationFailureKind::Io);
    assert_eq!(enospc_failure.os_error, Some(28));
    assert!(enospc_failure.retryable);

    let denied = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "permission denied",
    ));
    let denied_failure =
        InputPreparationFailure::from_storage_write_error(&denied, None, at).expect("denied");
    assert_eq!(denied_failure.kind, InputPreparationFailureKind::Io);
    assert_eq!(denied_failure.io_kind.as_deref(), Some("PermissionDenied"));
    assert!(!denied_failure.retryable);
    assert!(
        denied_failure
            .to_string()
            .contains("I/O error (PermissionDenied: permission denied)"),
        "unexpected io display: {denied_failure}"
    );

    // Domain conflicts and snapshot sentinels are not recorded as storage write failures.
    let conflict = anyhow::Error::new(
        crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation(
            "agent_state",
            "agent-a",
        ),
    );
    assert!(InputPreparationFailure::from_storage_write_error(&conflict, None, at).is_none());

    let retired = anyhow::Error::new(InputEvidenceSnapshotError::RetiredScope);
    assert!(InputPreparationFailure::from_preparation_error(
        &retired,
        InputPreparationFailureKind::StorageRead,
        None,
        at,
    )
    .is_none());
}

#[test]
fn input_evidence_not_prepared_yet_is_distinct_and_tracker_clear_semantics_hold() {
    let tracker = InputPreparationFailureTracker::default();
    let target = scope("agent-clear", 3);
    let at = Utc.with_ymd_and_hms(2026, 12, 24, 17, 5, 0).unwrap();

    // Without a recorded failure, unprepared_domain produces NotPreparedYet with agent/scope.
    let not_prepared = InputEvidenceSnapshotError::unprepared_domain(
        target.clone(),
        "resident input domain",
        tracker.latest(&target),
    );
    assert!(matches!(
        not_prepared,
        InputEvidenceSnapshotError::NotPreparedYet { .. }
    ));
    let rendered = not_prepared.to_string();
    assert!(
        rendered.contains(
            "input evidence not yet prepared for agent=agent-clear scope=incarnation:3: resident input domain"
        ),
        "unexpected NotPreparedYet display: {rendered}"
    );
    assert!(!rendered.contains("preparation failed"));

    // Write failure is cleared by clear_write_failure.
    let write_failure = InputPreparationFailure::from_storage_write_error(
        &sqlite_error(rusqlite::ffi::SQLITE_FULL, "database or disk is full"),
        Some("runtime_db.prepared_input.audit"),
        at,
    )
    .unwrap();
    tracker.record(&target, write_failure);
    assert!(tracker.latest(&target).is_some());
    tracker.clear_write_failure(&target);
    assert!(tracker.latest(&target).is_none());

    // Read failure is preserved by clear_write_failure, and cleared by clear().
    let read_failure = InputPreparationFailure::from_preparation_error(
        &sqlite_error(rusqlite::ffi::SQLITE_IOERR, "disk I/O error"),
        InputPreparationFailureKind::StorageRead,
        Some("input_preparation.coverage_miss"),
        at,
    )
    .unwrap();
    tracker.record(&target, read_failure);
    tracker.clear_write_failure(&target);
    assert!(
        tracker.latest(&target).is_some(),
        "write success must not erase a read preparation failure"
    );
    tracker.clear(&target);
    assert!(tracker.latest(&target).is_none());
}

#[test]
fn input_evidence_needs_preparation_family_includes_scope_and_classifies_accurately() {
    let target = scope("agent-classify", 4);
    let at = Utc.with_ymd_and_hms(2026, 12, 24, 17, 10, 0).unwrap();

    // 1. Retryable PreparationFailed (SQLITE_FULL).
    let full_failure = InputPreparationFailure::from_storage_write_error(
        &sqlite_error(rusqlite::ffi::SQLITE_FULL, "database or disk is full"),
        Some("runtime_db.prepared_input.audit"),
        at,
    )
    .unwrap();
    let prep_failed = anyhow::Error::new(InputEvidenceSnapshotError::PreparationFailed {
        scope: target.clone(),
        detail: "resident input domain",
        failure: full_failure,
    });
    let desc = describe_runtime_error(&prep_failed);
    assert_eq!(desc.domain, RuntimeErrorDomain::Storage);
    assert_eq!(desc.code, "input_evidence_preparation_failed");
    assert!(desc.retryable);
    assert!(desc.operator_message.contains("agent=agent-classify"));
    assert!(desc.operator_message.contains("scope=incarnation:4"));
    assert!(desc.operator_message.contains("sqlite code 13"));
    assert_eq!(
        desc.safe_context.get("agent_id").map(String::as_str),
        Some("agent-classify")
    );
    assert_eq!(
        desc.safe_context
            .get("identity_incarnation")
            .map(String::as_str),
        Some("4")
    );
    assert_eq!(
        desc.safe_context.get("sqlite_code").map(String::as_str),
        Some("13")
    );
    assert_eq!(
        desc.safe_context.get("attempts").map(String::as_str),
        Some("1")
    );

    // 2. NotPreparedYet (transient pre-dispatch state).
    let not_prepared = anyhow::Error::new(InputEvidenceSnapshotError::NotPreparedYet {
        scope: target.clone(),
        detail: "loaded context input domain",
    });
    let desc = describe_runtime_error(&not_prepared);
    assert_eq!(desc.domain, RuntimeErrorDomain::Runtime);
    assert_eq!(desc.code, "input_evidence_not_prepared");
    assert!(desc.retryable);
    assert!(desc.operator_message.contains("agent=agent-classify"));
    assert!(desc.operator_message.contains("scope=incarnation:4"));
    assert_eq!(
        desc.safe_context
            .get("preparation_state")
            .map(String::as_str),
        Some("not_prepared")
    );

    // 3. Scoped record-level NeedsPreparation.
    let needs_prep = anyhow::Error::new(InputEvidenceSnapshotError::needs_preparation(
        &target,
        "golden-history-v123",
    ));
    let desc = describe_runtime_error(&needs_prep);
    assert_eq!(desc.domain, RuntimeErrorDomain::Storage);
    assert_eq!(desc.code, "input_evidence_needs_preparation");
    assert!(!desc.retryable);
    assert!(desc
        .operator_message
        .contains("input evidence needs qualified preparation: golden-history-v123"));
    assert!(desc
        .operator_message
        .contains("agent=agent-classify scope=incarnation:4"));
    assert_eq!(
        desc.safe_context.get("agent_id").map(String::as_str),
        Some("agent-classify")
    );

    // 4. UnprovableAttemptTurn carries owning agent attribution.
    let unprovable = anyhow::Error::new(InputEvidenceSnapshotError::UnprovableAttemptTurn(
        UnprovableAttemptTurn {
            agent_id: "agent-classify".into(),
            attempt_id: "attempt-1".into(),
            turn_id: Some("turn-1".into()),
            source_message_id: Some("msg-1".into()),
            reason: "started/assigned Attempt Turn is missing",
        },
    ));
    let desc = describe_runtime_error(&unprovable);
    assert_eq!(desc.domain, RuntimeErrorDomain::Storage);
    assert_eq!(desc.code, "input_evidence_unprovable_attempt_turn");
    assert!(!desc.retryable);
    assert!(desc.operator_message.contains("agent agent-classify"));
    assert_eq!(
        desc.safe_context.get("agent_id").map(String::as_str),
        Some("agent-classify")
    );
    assert_eq!(
        desc.safe_context.get("attempt_id").map(String::as_str),
        Some("attempt-1")
    );
}

#[test]
fn input_evidence_tracker_evicts_oldest_scope_at_capacity() {
    let tracker = InputPreparationFailureTracker::default();
    let base = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let err = sqlite_error(rusqlite::ffi::SQLITE_FULL, "database or disk is full");

    for index in 0..=(MAX_TRACKED_SCOPES as u64) {
        let s = scope(&format!("agent-{index}"), 1);
        let at = base + chrono::Duration::seconds(index as i64);
        let failure = InputPreparationFailure::from_storage_write_error(&err, None, at).unwrap();
        tracker.record(&s, failure);
    }

    assert!(
        tracker.latest(&scope("agent-0", 1)).is_none(),
        "oldest scope should have been evicted once capacity was exceeded"
    );
    assert!(
        tracker
            .latest(&scope(&format!("agent-{MAX_TRACKED_SCOPES}"), 1))
            .is_some(),
        "newest scope should remain tracked"
    );
}
