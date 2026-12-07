use anyhow::{anyhow, Result};
use holon_storage::{
    connection::is_retryable_db_error, RuntimeDbRetryableError, RuntimeStateTransitionConflict,
};
use rusqlite::ffi::ErrorCode;

#[test]
fn runtime_db_retryable_error_classification_covers_typed_and_sqlite_errors() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("runtime.sqlite");
    let sqlite = |code, message: Option<&str>| {
        anyhow::Error::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code,
                extended_code: 0,
            },
            message.map(str::to_string),
        ))
    };

    for (case, error, expected) in [
        (
            "retryable_db_error_with_context",
            anyhow::Error::from(RuntimeDbRetryableError::new(
                "starting immediate transaction",
                &db_path,
                "database is locked",
            ))
            .context("processing message"),
            true,
        ),
        ("plain_error", anyhow!("not a db lock"), false),
        (
            "retryable_state_transition_conflict",
            anyhow::Error::new(RuntimeStateTransitionConflict::revision(
                "work-item-1",
                "agent_state_revision_conflict",
                Some(1),
                Some(2),
                true,
            ))
            .context("processing message"),
            true,
        ),
        (
            "non_retryable_state_transition_conflict",
            anyhow::Error::new(RuntimeStateTransitionConflict::new(
                "agent_state",
                "agent-1",
                "active",
                "deleted",
            )),
            false,
        ),
        (
            "sqlite_locked",
            sqlite(ErrorCode::DatabaseLocked, Some("database is locked"))
                .context("inserting audit event"),
            true,
        ),
        (
            "sqlite_busy",
            sqlite(ErrorCode::DatabaseBusy, Some("database is busy"))
                .context("updating transcript entry"),
            true,
        ),
        (
            "sqlite_constraint",
            sqlite(ErrorCode::ConstraintViolation, None),
            false,
        ),
    ] {
        assert_eq!(is_retryable_db_error(&error), expected, "case={case}");
    }
    Ok(())
}
