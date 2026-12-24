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
            ChildInvocationDiagnosticFailure::Persist(ChildInvocationRecoveryStage::Commit),
            "task-1",
            "child-1",
            ChildInvocationReason::MonitorCommitFailed,
            &error,
        );
    });
    for field in [
        "operation=\"persist\"",
        "stage=\"commit\"",
        "reason=MonitorCommitFailed",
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
