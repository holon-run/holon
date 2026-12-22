use super::*;
use crate::runtime::resident_input_evidence::{
    InputEvidenceFamily, InputEvidenceKey, InputEvidenceReadError,
};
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

fn full() -> AnyhowError {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: rusqlite::ErrorCode::DiskFull,
            extended_code: rusqlite::ffi::SQLITE_FULL,
        },
        Some("SQL secret".into()),
    )
    .into()
}

#[test]
fn missing_mandatory_tool_evidence_is_non_retryable_and_safe() {
    let error: AnyhowError = InputEvidenceReadError::MissingMandatory(InputEvidenceKey::new(
        InputEvidenceFamily::ToolExecution,
        "tool-execution-42",
    ))
    .into();
    let descriptor = describe_runtime_error(&error);

    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "input_evidence_tool_execution_missing");
    assert!(!descriptor.retryable);
    assert_eq!(
        descriptor.safe_context.get("tool_execution_id"),
        Some(&"tool-execution-42".to_string())
    );
    assert!(descriptor
        .recovery_hint
        .as_deref()
        .is_some_and(|hint| hint.contains("quarantine")));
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
        let public_desc = describe_runtime_error(&error);
        let msg_desc = describe_message_error(&error);
        for desc in [&public_desc, &msg_desc] {
            assert_eq!(desc.code, code);
            assert_eq!(desc.retryable, retryable);
            assert_eq!(desc.safe_context["phase"], phase);
            assert_eq!(desc.safe_context["sqlite_code"], "5");
            assert_eq!(desc.safe_context["sqlite_extended_code"], "5");
        }
        if phase == "unknown" {
            assert_eq!(
                public_desc.safe_context["missing_evidence"],
                "no_transaction_marker"
            );
            assert!(!public_desc.safe_context.contains_key("call_site"));
            assert_eq!(msg_desc.safe_context["call_site"], "message_processing");
        } else {
            assert_eq!(msg_desc.safe_context["attempt"], "original");
            assert_eq!(
                msg_desc.safe_context["certainty"],
                if retryable {
                    "definitely_not_committed"
                } else {
                    "indeterminate"
                }
            );
            assert_eq!(
                msg_desc.safe_context["persistence_certainty"],
                msg_desc.safe_context["certainty"]
            );
        }
        assert!(msg_desc.source_chain.is_empty());
        assert!(!format!("{msg_desc:?}").contains("secret"));
    }
}

#[test]
fn runtime_db_full_message_error_is_sanitized() {
    let error = rollback(full());
    let public_desc = describe_runtime_error(&error);
    let msg_desc = describe_message_error(&error);

    assert_eq!(public_desc.code, "runtime_db_full");
    assert!(public_desc.retryable);
    assert_eq!(msg_desc.code, "runtime_db_full");
    assert!(msg_desc.retryable);
    assert_eq!(msg_desc.safe_context["phase"], "callback");
    assert_eq!(msg_desc.safe_context["sqlite_code"], "13");
    assert_eq!(msg_desc.safe_context["sqlite_extended_code"], "13");
    assert_eq!(
        msg_desc.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
    assert!(msg_desc.source_chain.is_empty());
    assert_eq!(
        msg_desc.recovery_hint.as_deref(),
        Some(
            "Check the original receipt, tool executions and external effects; do not resend without confirmation"
        )
    );
    assert!(!format!("{msg_desc:?}").contains("secret"));
}

#[test]
fn public_describe_runtime_error_preserves_retryable_operation_hint() {
    let retryable_err: AnyhowError = AnyhowError::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        None,
    ))
    .context(RuntimeDbRetryableError::new(
        "observer publication",
        std::path::Path::new("runtime.sqlite"),
        "database is locked",
    ));
    let public_desc = describe_runtime_error(&retryable_err);
    assert_eq!(public_desc.code, "runtime_db_busy");
    assert!(public_desc.retryable);
    assert_eq!(
        public_desc.recovery_hint.as_deref(),
        Some("retry the operation")
    );
    assert!(!public_desc.source_chain.is_empty());
    assert!(
        !public_desc.safe_context.contains_key("missing_evidence"),
        "context-attached RuntimeDbRetryableError must not report missing_evidence"
    );
    assert!(!public_desc.safe_context.contains_key("call_site"));

    let msg_desc = describe_message_error(&retryable_err);
    assert!(msg_desc.source_chain.is_empty());
    assert!(!msg_desc.safe_context.contains_key("missing_evidence"));
    assert!(!msg_desc.safe_context.contains_key("call_site"));
    assert_eq!(
        msg_desc.recovery_hint.as_deref(),
        Some("Check the original receipt, tool executions and external effects; do not resend without confirmation")
    );
}

#[test]
fn exhausted_task_transition_preserves_rolled_back_transaction_evidence() {
    use crate::runtime::{
        resident_task::{TaskFamily, TaskKey},
        TaskTransitionRetryExhausted,
    };
    use crate::runtime_db::task_snapshot::TaskSnapshotError;

    let domain_err = mark_persistence_failure(
        AnyhowError::new(TaskSnapshotError::CanonicalChanged(TaskKey::new(
            TaskFamily::Task,
            "task-5457",
        ))),
        PersistenceCertainty::DefinitelyNotCommitted,
        Phase::Callback,
        None,
    );
    let exhausted = AnyhowError::new(TaskTransitionRetryExhausted::new(domain_err));
    let desc = describe_runtime_error(&exhausted);
    assert_eq!(desc.domain, RuntimeErrorDomain::Task);
    assert_eq!(desc.code, "task_canonical_changed");
    assert!(desc.retryable);
    assert_eq!(desc.safe_context["phase"], "callback");
    assert_eq!(desc.safe_context["certainty"], "definitely_not_committed");
    assert_eq!(
        desc.safe_context["persistence_certainty"],
        "definitely_not_committed"
    );
    assert!(!desc.safe_context.contains_key("missing_evidence"));
}

#[test]
fn recovery_write_is_not_evidence_for_the_original_attempt() {
    use holon_storage::persistence::{
        mark_original_input_recovery_failure, original_input_attempt_certainty,
    };
    let error: AnyhowError = Wrapped(mark_original_input_recovery_failure(rollback(busy()))).into();
    assert_eq!(original_input_attempt_certainty(&error), None);
    let desc = describe_message_error(&error);
    assert_eq!(desc.safe_context["attempt"], "recovery");
    assert_eq!(desc.safe_context["certainty"], "definitely_not_committed");
    let outer = rollback(error);
    assert_eq!(original_input_attempt_certainty(&outer), None);
    assert_eq!(
        describe_message_error(&outer).safe_context["attempt"],
        "recovery"
    );
}

#[test]
fn observer_busy_wrapper_takes_precedence_over_inner_mutation_owner_error() {
    use crate::runtime::mutation_owner::{MutationOwnerError, RecoveryKey};

    let key = RecoveryKey {
        agent_id: "default".into(),
        identity_incarnation: 1,
        operation_id: "op_secret_123".into(),
    };
    let wrapped_reconcile: AnyhowError = AnyhowError::new(MutationOwnerError::NeedsReconcile(
        key.clone(),
    ))
    .context(RuntimeDbRetryableError::new(
        "observer publication",
        std::path::Path::new("runtime.sqlite"),
        "agent mutation requires reconciliation",
    ));
    let wrapped_desc = describe_runtime_error(&wrapped_reconcile);
    assert_eq!(wrapped_desc.domain, RuntimeErrorDomain::Storage);
    assert_eq!(wrapped_desc.code, "runtime_db_busy");
    assert!(wrapped_desc.retryable);
    assert_eq!(
        wrapped_desc.safe_context["operation"],
        "observer publication"
    );

    let wrapped_busy: AnyhowError =
        AnyhowError::new(MutationOwnerError::Busy).context(RuntimeDbRetryableError::new(
            "cold observer publication",
            std::path::Path::new("runtime.sqlite"),
            "agent mutation owner is busy",
        ));
    let busy_desc = describe_runtime_error(&wrapped_busy);
    assert_eq!(busy_desc.domain, RuntimeErrorDomain::Storage);
    assert_eq!(busy_desc.code, "runtime_db_busy");
    assert!(busy_desc.retryable);

    let bare_reconcile = AnyhowError::new(MutationOwnerError::NeedsReconcile(key));
    let bare_desc = describe_runtime_error(&bare_reconcile);
    assert_eq!(bare_desc.domain, RuntimeErrorDomain::Runtime);
    assert_eq!(bare_desc.code, "agent_reconciliation_pending");
    assert!(bare_desc.retryable);
    assert!(!format!("{bare_desc:?}").contains("op_secret_123"));
}
