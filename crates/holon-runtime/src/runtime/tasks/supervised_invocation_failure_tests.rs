use super::*;

#[test]
fn supervised_invocation_resolution_failure_logs_safe_storage_metadata_once() {
    let sqlite = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT),
        Some("sensitive source text".into()),
    );
    let error =
        anyhow::Error::new(sqlite).context(crate::runtime_db::RuntimeDbRetryableError::new(
            "read_invocation",
            std::path::Path::new("/private/path/runtime.db"),
            "sensitive wrapper text",
        ));
    let mut reported = false;
    let logs = capture(|| {
        for _ in 0..2 {
            assert_eq!(
                supervised_invocation_resolution_failure(
                    "task-1",
                    "child-1",
                    &error,
                    &mut reported
                ),
                (
                    ChildInvocationRecoveryState::RecoveryBlocked,
                    ChildInvocationReason::ResolutionFailed,
                ),
            );
        }
    });
    assert_eq!(logs.lines().count(), 1, "{logs}");
    for field in [
            "operation=\"resolve\"",
            "reason=ResolutionFailed",
            "domain=Storage",
            "code=\"runtime_db_busy\"",
            "retryable=true",
            "operator_message=\"runtime database operation read_invocation is temporarily unavailable\"",
            "db_operation=\"read_invocation\"",
            "sqlite_code=5",
            "sqlite_extended_code=517",
        ] {
            assert!(logs.contains(field), "missing {field}: {logs}");
        }
    assert!(!logs.contains("sensitive"));
    assert!(!logs.contains("runtime.db"));
}

#[test]
fn supervised_invocation_unknown_error_does_not_log_untrusted_text() {
    let error = anyhow::anyhow!("sensitive source text").context("sensitive outer text");
    let logs = capture(|| {
        log_supervised_invocation_failure(
            ChildInvocationDiagnosticFailure::Persist {
                stage: ChildInvocationRecoveryStage::Commit,
                step: ChildInvocationPersistStep::TaskTransition,
            },
            "task-1",
            "child-1",
            ChildInvocationReason::MonitorCommitFailed,
            &error,
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"commit\"",
        "persist_step=\"task_transition\"",
        "persist_status=\"failed\"",
        "resolution_reason=MonitorCommitFailed",
        "domain=Unknown",
        "code=\"runtime_error\"",
        "retryable=false",
        "operator_message=\"runtime operation failed\"",
    ] {
        assert!(logs.contains(field), "missing {field}: {logs}");
    }
    assert!(!logs.contains("sensitive"));
    assert!(!logs.contains("sqlite_code"));
}

#[test]
fn supervised_invocation_persist_resolve_classifies_storage_observation_and_conflict_safely() {
    let sqlite_trigger = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ffi::ErrorCode::ConstraintViolation,
            extended_code: 1811,
        },
        Some("private trigger detail /secret/path".into()),
    ));
    let storage_logs = capture(|| {
        log_supervised_invocation_persist_decision(
            ChildInvocationRecoveryStage::Resolve,
            ChildInvocationPersistStep::TaskTransition,
            "task-1",
            "child-1",
            ChildInvocationReason::ResolutionFailed,
            &sqlite_trigger,
            DiagnosticPersistDecision::FirstFailureRetryScheduled {
                attempt: 1,
                max_attempts: DIAGNOSTIC_PERSIST_MAX_ATTEMPTS,
            },
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"task_transition\"",
        "persist_status=\"failed\"",
        "persist_attempt=1",
        "resolution_reason=ResolutionFailed",
        "domain=Storage",
        "code=\"runtime_db_constraint\"",
        "retryable=false",
        "operator_message=\"runtime database constraint failed\"",
        "sqlite_code=19",
        "sqlite_extended_code=1811",
    ] {
        assert!(
            storage_logs.contains(field),
            "missing {field}: {storage_logs}"
        );
    }
    assert!(!storage_logs.contains("private trigger detail"));
    assert!(!storage_logs.contains("/secret/path"));

    let host_error = anyhow::Error::new(crate::host::RuntimeHostUnavailable)
        .context("sensitive observation wrapper /private/home");
    let observation_logs = capture(|| {
        log_supervised_invocation_persist_decision(
            ChildInvocationRecoveryStage::Resolve,
            ChildInvocationPersistStep::Observation,
            "task-1",
            "child-1",
            ChildInvocationReason::ResolutionFailed,
            &host_error,
            DiagnosticPersistDecision::PermanentFailureAbandoned { attempt: 1 },
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"observation\"",
        "persist_status=\"abandoned\"",
        "persist_attempt=1",
        "persist_max_attempts=1",
        "resolution_reason=ResolutionFailed",
        "domain=Runtime",
        "code=\"runtime_host_unavailable\"",
        "retryable=false",
        "operator_message=\"runtime host is no longer available\"",
    ] {
        assert!(
            observation_logs.contains(field),
            "missing {field}: {observation_logs}"
        );
    }
    assert!(!observation_logs.contains("sensitive"));
    assert!(!observation_logs.contains("/private/home"));

    let retired_error =
        anyhow::Error::new(crate::runtime_db::task_snapshot::TaskSnapshotError::RetiredScope)
            .context("sensitive scope text");
    let task_record_logs = capture(|| {
        log_supervised_invocation_persist_decision(
            ChildInvocationRecoveryStage::Resolve,
            ChildInvocationPersistStep::TaskRecord,
            "task-1",
            "child-1",
            ChildInvocationReason::MissingInvocationBinding,
            &retired_error,
            DiagnosticPersistDecision::PermanentFailureAbandoned { attempt: 1 },
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_step=\"task_record\"",
        "persist_status=\"abandoned\"",
        "resolution_reason=MissingInvocationBinding",
        "domain=Conflict",
        "code=\"task_scope_retired\"",
        "retryable=false",
        "operator_message=\"task scope retired or has no state\"",
    ] {
        assert!(
            task_record_logs.contains(field),
            "missing {field}: {task_record_logs}"
        );
    }
    assert!(!task_record_logs.contains("sensitive"));
}

#[test]
fn supervised_invocation_degraded_observation_sanitizes_untrusted_text() {
    let sqlite = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ffi::ErrorCode::ConstraintViolation,
            extended_code: 1811,
        },
        Some("sensitive sqlite text /private/runtime.db".into()),
    ));
    let degraded = degraded_supervised_invocation_observation(&sqlite);
    assert_eq!(degraded["observation_unavailable"], true);
    assert_eq!(degraded["error_domain"], "storage");
    assert_eq!(degraded["error_code"], "runtime_db_constraint");
    assert_eq!(degraded["retryable"], false);
    assert_eq!(degraded["sqlite_code"], 19);
    assert_eq!(degraded["sqlite_extended_code"], 1811);
    assert!(!degraded.to_string().contains("sensitive"));
    assert!(!degraded.to_string().contains("runtime.db"));

    let unknown = anyhow::anyhow!("secret task payload").context("/home/private/file");
    let degraded_unknown = degraded_supervised_invocation_observation(&unknown);
    assert_eq!(degraded_unknown["observation_unavailable"], true);
    assert_eq!(degraded_unknown["error_domain"], "unknown");
    assert_eq!(degraded_unknown["error_code"], "runtime_error");
    assert_eq!(degraded_unknown["retryable"], false);
    assert!(!degraded_unknown.to_string().contains("secret"));
    assert!(!degraded_unknown.to_string().contains("/home/private"));
}

#[test]
fn supervised_invocation_diagnostic_persist_tracker_is_bounded_idempotent_and_observable() {
    let mut tracker = DiagnosticPersistTracker::with_limits(
        3,
        Duration::from_millis(500),
        Duration::from_secs(2),
    );
    let target = (
        ChildInvocationRecoveryState::RecoveryBlocked,
        ChildInvocationReason::ResolutionFailed,
    );
    let t0 = tokio::time::Instant::now();
    assert!(tracker.should_attempt(target, t0));
    assert_eq!(
        tracker.record_failure(target, t0, false),
        DiagnosticPersistDecision::FirstFailureRetryScheduled {
            attempt: 1,
            max_attempts: 3,
        }
    );
    // Suppressed during exponential backoff.
    assert!(!tracker.should_attempt(target, t0 + Duration::from_millis(499)));
    assert!(tracker.should_attempt(target, t0 + Duration::from_millis(500)));
    assert_eq!(
        tracker.record_failure(target, t0 + Duration::from_millis(500), false),
        DiagnosticPersistDecision::RetryFailed {
            attempt: 2,
            max_attempts: 3,
        }
    );
    // Backoff doubled to 1000ms.
    assert!(!tracker.should_attempt(target, t0 + Duration::from_millis(1499)));
    assert!(tracker.should_attempt(target, t0 + Duration::from_millis(1500)));
    assert_eq!(
        tracker.record_failure(target, t0 + Duration::from_millis(1500), false),
        DiagnosticPersistDecision::RetryBudgetExhausted {
            attempts: 3,
            max_attempts: 3,
        }
    );
    // Once exhausted, the unchanged diagnostic is not retried indefinitely.
    assert!(!tracker.should_attempt(target, t0 + Duration::from_secs(60)));

    // A different diagnostic reason resets the retry budget and can recover cleanly.
    let next_target = (
        ChildInvocationRecoveryState::RecoveryBlocked,
        ChildInvocationReason::MissingInvocationBinding,
    );
    assert!(tracker.should_attempt(next_target, t0 + Duration::from_secs(60)));
    assert_eq!(
        tracker.record_failure(next_target, t0 + Duration::from_secs(60), false),
        DiagnosticPersistDecision::FirstFailureRetryScheduled {
            attempt: 1,
            max_attempts: 3,
        }
    );
    assert_eq!(tracker.record_success(next_target), 1);
    // Idempotent after persistence.
    assert!(!tracker.should_attempt(next_target, t0 + Duration::from_secs(120)));

    // Permanent failures stop immediately on attempt 1.
    let permanent_target = (
        ChildInvocationRecoveryState::Pending,
        ChildInvocationReason::AwaitingAdmission,
    );
    assert!(tracker.should_attempt(permanent_target, t0));
    assert_eq!(
        tracker.record_failure(permanent_target, t0, true),
        DiagnosticPersistDecision::PermanentFailureAbandoned { attempt: 1 }
    );
    assert!(!tracker.should_attempt(permanent_target, t0 + Duration::from_secs(60)));

    assert!(is_permanent_diagnostic_persist_failure(
        &anyhow::Error::new(crate::host::RuntimeHostUnavailable)
    ));
    assert!(is_permanent_diagnostic_persist_failure(
        &anyhow::Error::new(crate::runtime_db::task_snapshot::TaskSnapshotError::RetiredScope)
    ));
    assert!(!is_permanent_diagnostic_persist_failure(&anyhow::anyhow!(
        "transient failure"
    )));

    let recovered_logs = capture(|| {
        log_supervised_invocation_persist_recovered(
            ChildInvocationRecoveryStage::Resolve,
            "task-1",
            "child-1",
            ChildInvocationReason::ResolutionFailed,
            2,
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"resolve\"",
        "persist_status=\"recovered\"",
        "resolution_reason=ResolutionFailed",
        "prior_failures=2",
        "persist_attempts=3",
        "persisted supervised invocation diagnostic after retry",
    ] {
        assert!(
            recovered_logs.contains(field),
            "missing {field}: {recovered_logs}"
        );
    }
}

fn capture(run: impl FnOnce()) -> String {
    let output = Arc::new(crate::host::InvocationDiagnosticLog::default());
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(output.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    output.text()
}
