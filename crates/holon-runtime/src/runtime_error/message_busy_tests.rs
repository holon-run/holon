use super::*;
use holon_storage::persistence::{mark_persistence_failure, PersistenceFailurePhase as Phase};

#[derive(Debug, thiserror::Error)]
#[error("wrapped SQL secret")]
struct Wrapped(#[source] AnyhowError);

fn busy() -> AnyhowError {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        Some("SQL secret".into()),
    )
    .into()
}

fn rollback(err: AnyhowError) -> AnyhowError {
    mark_persistence_failure(
        err,
        PersistenceCertainty::DefinitelyNotCommitted,
        Phase::Callback,
        None,
    )
}

fn commit_unknown() -> AnyhowError {
    mark_persistence_failure(
        busy(),
        PersistenceCertainty::Indeterminate,
        Phase::Commit,
        None,
    )
}

#[test]
fn ordinary_busy_across_error_boundaries() {
    for (error, code, phase, retryable) in [
        (busy(), "runtime_db_locked", "unknown", false),
        (rollback(busy()), "runtime_db_busy", "callback", true),
        (
            Wrapped(rollback(busy())).into(),
            "runtime_db_busy",
            "callback",
            true,
        ),
        (
            Wrapped(commit_unknown()).into(),
            "runtime_db_outcome_unknown",
            "commit",
            false,
        ),
        (
            rollback(Wrapped(commit_unknown()).into()),
            "runtime_db_outcome_unknown",
            "commit",
            false,
        ),
    ] {
        let desc = describe_runtime_error(&error);
        assert_eq!(desc.code, code);
        assert_eq!(desc.retryable, retryable);
        assert_eq!(desc.safe_context["phase"], phase);
        assert_eq!(desc.safe_context["sqlite_code"], "5");
        assert_eq!(desc.safe_context["sqlite_extended_code"], "5");
        if phase == "unknown" {
            assert_eq!(
                desc.safe_context["missing_evidence"],
                "no_transaction_marker"
            );
            assert_eq!(
                describe_message_error(&error).safe_context["call_site"],
                "message_processing"
            );
        } else {
            assert_eq!(desc.safe_context["attempt"], "original");
            assert_eq!(
                desc.safe_context["certainty"],
                if retryable {
                    "definitely_not_committed"
                } else {
                    "indeterminate"
                }
            );
        }
        assert!(!format!("{desc:?}").contains("secret"));
    }
}

#[test]
fn recovery_write_is_not_evidence_for_the_original_attempt() {
    use holon_storage::persistence::{
        mark_original_input_recovery_failure, original_input_attempt_certainty,
    };
    let error = Wrapped(mark_original_input_recovery_failure(rollback(busy()))).into();
    assert_eq!(original_input_attempt_certainty(&error), None);
    let desc = describe_runtime_error(&error);
    assert_eq!(desc.safe_context["attempt"], "recovery");
    assert_eq!(desc.safe_context["certainty"], "definitely_not_committed");
    let outer = rollback(error);
    assert_eq!(original_input_attempt_certainty(&outer), None);
    assert_eq!(
        describe_runtime_error(&outer).safe_context["attempt"],
        "recovery"
    );
}
