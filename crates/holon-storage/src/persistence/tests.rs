use super::*;
use std::cell::Cell;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Result};
use rusqlite::{Connection, Transaction};

use crate::connection::{
    is_retryable_db_error, is_retryable_transaction_error, run_transaction_on_connection,
};
use crate::write_queue::RuntimeDbWriteContext;
use crate::{RuntimeDbRetryableError, RuntimeStateTransitionConflict};

fn transaction<T>(
    connection: &Connection,
    f: impl FnOnce(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    run_transaction_on_connection(
        connection,
        Path::new("persistence-test.sqlite"),
        RuntimeDbWriteContext::sync("persistence_test", "test_rows"),
        Duration::ZERO,
        Duration::ZERO,
        crate::write_queue::RuntimeDbTransactionBegin::Immediate,
        None,
        f,
    )
}

#[test]
fn conflict_retry_respects_certainty_through_outer_context() {
    for certainty in [
        Some(PersistenceCertainty::Indeterminate),
        Some(PersistenceCertainty::DefinitelyNotCommitted),
        None,
    ] {
        let error = anyhow::Error::new(RuntimeStateTransitionConflict::revision(
            "agent-1",
            "agent_state_revision_conflict",
            Some(1),
            Some(2),
            true,
        ));
        let error = match certainty {
            Some(certainty) => {
                mark_persistence_failure(error, certainty, PersistenceFailurePhase::Rollback, None)
            }
            None => error,
        }
        .context("outer command context");

        let conflict = retryable_state_transition_conflict(&error);
        assert_eq!(
            conflict.is_some(),
            certainty != Some(PersistenceCertainty::Indeterminate)
        );
        if let Some(conflict) = conflict {
            assert_eq!(conflict.code(), "agent_state_revision_conflict");
            assert_eq!(conflict.record_id(), "agent-1");
        }
        assert!(error
            .downcast_ref::<RuntimeStateTransitionConflict>()
            .is_some());
    }

    let non_retryable = anyhow::Error::new(RuntimeStateTransitionConflict::revision(
        "agent-1",
        "agent_state_revision_conflict",
        Some(1),
        Some(2),
        false,
    ));
    assert!(retryable_state_transition_conflict(&non_retryable).is_none());
    assert!(retryable_state_transition_conflict(&anyhow!("not a conflict")).is_none());
}

#[test]
fn persistence_context_preserves_original_downcast_and_message() {
    let conflict = RuntimeStateTransitionConflict::revision(
        "agent-1",
        "agent_state_revision_conflict",
        Some(1),
        Some(2),
        true,
    );
    let error = anyhow::Error::new(conflict).context("processing command");
    let message = error.to_string();
    let error = mark_persistence_failure(
        error,
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    )
    .context("caller context");

    assert!(error
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .is_some());
    assert!(error.downcast_ref::<PersistenceFailure>().is_some());
    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
    assert!(error.chain().any(|source| source
        .downcast_ref::<RuntimeStateTransitionConflict>()
        .is_some()));
    assert_eq!(error.chain().nth(1).unwrap().to_string(), message);
    assert!(is_retryable_db_error(&error));
    assert!(!is_retryable_transaction_error(&error));
    assert_eq!(persistence_certainty(&anyhow!("untagged")), None);
}

#[test]
fn persistence_begin_failure_never_runs_callback() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("BEGIN IMMEDIATE;")?;
    let called = Cell::new(false);
    let error = transaction(&connection, |_| {
        called.set(true);
        Ok(())
    })
    .expect_err("nested BEGIN must fail before the callback");

    assert!(!called.get());
    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
    assert_eq!(
        error.downcast_ref::<PersistenceFailure>().unwrap().phase(),
        PersistenceFailurePhase::Begin
    );
    assert!(error.downcast_ref::<rusqlite::Error>().is_some());
    connection.execute_batch("ROLLBACK;")?;
    Ok(())
}

#[test]
fn persistence_callback_failure_requires_explicit_rollback() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("CREATE TABLE test_rows (value INTEGER);")?;
    let error = transaction(&connection, |tx| {
        tx.execute("INSERT INTO test_rows VALUES (1)", [])?;
        Err::<(), _>(anyhow!("force rollback"))
    })
    .expect_err("callback failure must return an error");

    assert_eq!(error.to_string(), "force rollback");
    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
    let failure = error.downcast_ref::<PersistenceFailure>().unwrap();
    assert_eq!(failure.phase(), PersistenceFailurePhase::Callback);
    assert_eq!(failure.rollback_error(), None);
    assert!(connection.is_autocommit());
    let rows: u64 = connection.query_row("SELECT count(*) FROM test_rows", [], |row| row.get(0))?;
    assert_eq!(rows, 0);
    Ok(())
}

#[test]
fn persistence_commit_failure_remains_indeterminate_after_drop_cleanup() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (
               parent_id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED
             );",
    )?;
    let error = transaction(&connection, |tx| {
        tx.execute("INSERT INTO child VALUES (1)", [])?;
        Ok(())
    })
    .expect_err("deferred constraint must fail at COMMIT");

    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::Indeterminate)
    );
    assert_eq!(
        error.downcast_ref::<PersistenceFailure>().unwrap().phase(),
        PersistenceFailurePhase::Commit
    );
    assert!(error.downcast_ref::<rusqlite::Error>().is_some());
    assert!(connection.is_autocommit());
    let rows: u64 = connection.query_row("SELECT count(*) FROM child", [], |row| row.get(0))?;
    assert_eq!(rows, 0);
    Ok(())
}

#[test]
fn persistence_failed_rollback_preserves_callback_error_and_diagnostic() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("CREATE TABLE test_rows (value INTEGER);")?;
    let error = transaction(&connection, |tx| {
        tx.execute("INSERT INTO test_rows VALUES (1)", [])?;
        // Deliberate fault injection: application callbacks must not control the transaction.
        tx.execute_batch("COMMIT;")?;
        Err::<(), _>(
            RuntimeDbRetryableError::new(
                "test callback",
                Path::new("persistence-test.sqlite"),
                "database is locked",
            )
            .into(),
        )
    })
    .expect_err("the explicit rollback must fail after the injected commit");

    assert_eq!(
        persistence_certainty(&error),
        Some(PersistenceCertainty::Indeterminate)
    );
    let failure = error.downcast_ref::<PersistenceFailure>().unwrap();
    assert_eq!(failure.phase(), PersistenceFailurePhase::Rollback);
    assert!(failure.rollback_error().is_some());
    assert!(error.downcast_ref::<RuntimeDbRetryableError>().is_some());
    assert!(!is_retryable_transaction_error(&error));
    assert!(!is_retryable_db_error(&error));
    let rows: u64 = connection.query_row("SELECT count(*) FROM test_rows", [], |row| row.get(0))?;
    assert_eq!(rows, 1);
    Ok(())
}

#[test]
fn persistence_indeterminate_blocks_lock_and_occ_retries_and_cannot_be_downgraded() {
    let lock = RuntimeDbRetryableError::new(
        "committing transaction",
        Path::new("persistence-test.sqlite"),
        "database is busy",
    );
    let conflict = RuntimeStateTransitionConflict::revision(
        "agent-1",
        "agent_state_revision_conflict",
        Some(1),
        Some(2),
        true,
    );
    for error in [anyhow::Error::new(lock), anyhow::Error::new(conflict)] {
        let error = mark_persistence_failure(
            error,
            PersistenceCertainty::Indeterminate,
            PersistenceFailurePhase::Commit,
            None,
        );
        let error = mark_persistence_failure(
            error.context("caller context"),
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        );
        assert_eq!(
            persistence_certainty(&error),
            Some(PersistenceCertainty::Indeterminate)
        );
        assert_eq!(
            error.downcast_ref::<PersistenceFailure>().unwrap().phase(),
            PersistenceFailurePhase::Commit
        );
        assert!(!is_retryable_transaction_error(&error));
        assert!(!is_retryable_db_error(&error));
    }
}

#[derive(Debug, thiserror::Error)]
#[error("wrapped storage error")]
struct ForeignWrapper(#[source] anyhow::Error);

#[test]
fn persistence_certainty_and_write_context_survive_foreign_source_wrappers() {
    for extended_code in [
        rusqlite::ffi::SQLITE_BUSY,
        rusqlite::ffi::SQLITE_BUSY_SNAPSHOT,
        rusqlite::ffi::SQLITE_LOCKED,
    ] {
        let sqlite_err = || -> anyhow::Error {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(extended_code),
                Some("sensitive SQL fragment".into()),
            )
            .into()
        };

        let rolled_back = attach_write_context(
            mark_persistence_failure(
                sqlite_err(),
                PersistenceCertainty::DefinitelyNotCommitted,
                PersistenceFailurePhase::Callback,
                None,
            ),
            "runtime_db.test_op",
            "test_table",
        );
        let wrapped_rollback: anyhow::Error = ForeignWrapper(rolled_back).into();
        assert_eq!(
            persistence_certainty(&wrapped_rollback),
            Some(PersistenceCertainty::DefinitelyNotCommitted),
            "extended_code={extended_code}"
        );
        let failure = persistence_failure(&wrapped_rollback).expect("chained failure");
        assert_eq!(failure.phase(), PersistenceFailurePhase::Callback);
        assert_eq!(failure.operation(), Some("runtime_db.test_op"));
        assert_eq!(failure.table(), Some("test_table"));
    }

    for extended_code in [
        rusqlite::ffi::SQLITE_BUSY,
        rusqlite::ffi::SQLITE_BUSY_SNAPSHOT,
        rusqlite::ffi::SQLITE_LOCKED,
        rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY,
    ] {
        let sqlite_err = || -> anyhow::Error {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(extended_code),
                Some("sensitive SQL fragment".into()),
            )
            .into()
        };

        // An outer rollback must never downgrade a wrapped inner Commit Indeterminate,
        // regardless of the SQLite extended result code.
        let commit_unknown = mark_persistence_failure(
            sqlite_err(),
            PersistenceCertainty::Indeterminate,
            PersistenceFailurePhase::Commit,
            None,
        );
        let wrapped_unknown: anyhow::Error = ForeignWrapper(commit_unknown).into();
        let outer = mark_persistence_failure(
            wrapped_unknown,
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        );
        assert_eq!(
            persistence_certainty(&outer),
            Some(PersistenceCertainty::Indeterminate),
            "extended_code={extended_code}"
        );
        assert_eq!(
            persistence_failure(&outer).unwrap().phase(),
            PersistenceFailurePhase::Commit
        );
    }
}

#[test]
fn non_lock_domain_contexts_stay_directly_downcastable_and_survive_foreign_boundary_helper() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CustomQueueCompareAndSetFailure;
    impl fmt::Display for CustomQueueCompareAndSetFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("queue compare-and-set sql failure")
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CustomTaskPreparationCandidateStale;
    impl fmt::Display for CustomTaskPreparationCandidateStale {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("task preparation candidate stale")
        }
    }

    let constraint_err = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER),
        Some("queue invariant rejected".into()),
    ))
    .context(CustomQueueCompareAndSetFailure);
    let tagged = attach_write_context(
        mark_persistence_failure(
            constraint_err,
            PersistenceCertainty::DefinitelyNotCommitted,
            PersistenceFailurePhase::Callback,
            None,
        ),
        "runtime_db.startup_recovery",
        "queue_entries",
    );
    assert_eq!(
        tagged.downcast_ref::<CustomQueueCompareAndSetFailure>(),
        Some(&CustomQueueCompareAndSetFailure),
        "non-lock rolled-back SQLite errors must preserve caller anyhow contexts"
    );
    assert!(tagged.downcast_ref::<rusqlite::Error>().is_some());
    assert_eq!(
        tagged
            .downcast_ref::<PersistenceFailure>()
            .and_then(PersistenceFailure::operation),
        Some("runtime_db.startup_recovery")
    );

    let foreign_tagged: anyhow::Error = ForeignWrapper(preserve_for_foreign_source(tagged)).into();
    let preserved = persistence_failure(&foreign_tagged).expect("preserved across foreign source");
    assert_eq!(
        preserved.certainty(),
        PersistenceCertainty::DefinitelyNotCommitted
    );
    assert_eq!(preserved.operation(), Some("runtime_db.startup_recovery"));
    assert_eq!(preserved.table(), Some("queue_entries"));

    let stale =
        anyhow!("candidate qualification changed").context(CustomTaskPreparationCandidateStale);
    let expected_msg = stale.to_string();
    let marked_stale = mark_original_input_recovery_failure(stale);
    assert!(
        marked_stale.is::<CustomTaskPreparationCandidateStale>(),
        "recovery marker must not hide non-lock domain anyhow contexts"
    );
    assert_eq!(marked_stale.to_string(), expected_msg);
    assert!(is_original_input_recovery_failure(&marked_stale));

    let foreign_stale: anyhow::Error =
        ForeignWrapper(preserve_for_foreign_source(marked_stale)).into();
    assert!(is_original_input_recovery_failure(&foreign_stale));
}

#[test]
fn recovery_marker_survives_wrapping_before_and_after_marking() {
    let busy = || -> anyhow::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None)
            .into()
    };
    let pre_wrapped: anyhow::Error = ForeignWrapper(mark_persistence_failure(
        busy(),
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    ))
    .into();
    let marked = mark_original_input_recovery_failure(pre_wrapped);
    let post_wrapped: anyhow::Error = ForeignWrapper(marked).into();
    let outer_rolled_back = mark_persistence_failure(
        post_wrapped,
        PersistenceCertainty::DefinitelyNotCommitted,
        PersistenceFailurePhase::Callback,
        None,
    );
    assert!(is_original_input_recovery_failure(&outer_rolled_back));
    assert_eq!(original_input_attempt_certainty(&outer_rolled_back), None);
    assert_eq!(
        persistence_certainty(&outer_rolled_back),
        Some(PersistenceCertainty::DefinitelyNotCommitted)
    );
}
