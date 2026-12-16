//! Transaction failure certainty, independent of SQLite's crash durability policy.

use std::fmt;

/// What a failed transaction attempt proves about its database writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceCertainty {
    /// The callback did not run, or its transaction explicitly rolled back.
    DefinitelyNotCommitted,
    /// The caller must reconcile the committed state before replaying the command.
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceFailurePhase {
    BeforeBegin,
    Begin,
    Callback,
    Rollback,
    Commit,
}

impl PersistenceFailurePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BeforeBegin => "before_begin",
            Self::Begin => "begin",
            Self::Callback => "callback",
            Self::Rollback => "rollback",
            Self::Commit => "commit",
        }
    }
}

/// Typed context attached to the original `anyhow::Error` without replacing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistenceFailure {
    certainty: PersistenceCertainty,
    phase: PersistenceFailurePhase,
    message: String,
    rollback_error: Option<String>,
    operation: Option<&'static str>,
    table: Option<&'static str>,
    sqlite_extended_code: Option<i32>,
}

impl PersistenceFailure {
    pub fn certainty(&self) -> PersistenceCertainty {
        self.certainty
    }

    pub fn phase(&self) -> PersistenceFailurePhase {
        self.phase
    }

    pub fn rollback_error(&self) -> Option<&str> {
        self.rollback_error.as_deref()
    }

    pub fn operation(&self) -> Option<&'static str> {
        self.operation
    }

    pub fn table(&self) -> Option<&'static str> {
        self.table
    }

    pub fn sqlite_extended_code(&self) -> Option<i32> {
        self.sqlite_extended_code
    }
}

impl fmt::Display for PersistenceFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Keep existing error messages while exposing certainty through downcast.
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PersistenceFailure {}

// An `anyhow` context layer is visible to `anyhow::Error::downcast_ref` on the
// owning error, but once a foreign `std::error::Error` takes ownership of that
// `anyhow::Error` via `#[source]`, `Error::source` only exposes concrete error
// nodes in the chain. Carry transaction certainty as a concrete chain node too
// while re-attaching direct storage contexts so existing `downcast_ref` callers
// see identical behavior.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
struct ChainedPersistenceFailure {
    failure: PersistenceFailure,
    #[source]
    source: anyhow::Error,
}

/// Most specific transaction failure evidence attached to `error`, across both
/// `anyhow` contexts and `std::error::Error::source` boundaries.
///
/// An inner `Indeterminate` failure always takes precedence over an outer
/// `DefinitelyNotCommitted` rollback.
pub fn persistence_failure(error: &anyhow::Error) -> Option<&PersistenceFailure> {
    let direct = error.downcast_ref::<PersistenceFailure>();
    if direct.is_some_and(|failure| failure.certainty == PersistenceCertainty::Indeterminate) {
        return direct;
    }
    if let Some(indeterminate) = error.chain().find_map(|source| {
        source
            .downcast_ref::<ChainedPersistenceFailure>()
            .map(|chained| &chained.failure)
            .or_else(|| source.downcast_ref::<PersistenceFailure>())
            .filter(|failure| failure.certainty == PersistenceCertainty::Indeterminate)
    }) {
        return Some(indeterminate);
    }
    direct.or_else(|| {
        error.chain().find_map(|source| {
            source
                .downcast_ref::<ChainedPersistenceFailure>()
                .map(|chained| &chained.failure)
                .or_else(|| source.downcast_ref::<PersistenceFailure>())
        })
    })
}

/// Untagged errors carry no persistence guarantee.
///
/// This describes one transaction attempt, not external effects in its callback,
/// enqueue acceptance, or durability across an OS or power failure.
pub fn persistence_certainty(error: &anyhow::Error) -> Option<PersistenceCertainty> {
    persistence_failure(error).map(PersistenceFailure::certainty)
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct OriginalInputRecoveryFailure {
    message: String,
    #[source]
    source: anyhow::Error,
}

pub fn is_original_input_recovery_failure(error: &anyhow::Error) -> bool {
    error.is::<OriginalInputRecoveryFailure>()
        || error
            .chain()
            .any(|source| source.is::<OriginalInputRecoveryFailure>())
}

pub fn mark_original_input_recovery_failure(error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    let top_failure = persistence_failure(&error).cloned();
    let direct_contexts = DirectStorageContexts::capture(&error);
    let wrapped = direct_contexts.apply(anyhow::Error::new(OriginalInputRecoveryFailure {
        message,
        source: error,
    }));
    match top_failure {
        Some(failure) => wrapped.context(failure),
        None => wrapped,
    }
}

/// Recovery transaction certainty cannot release the original business capsule.
/// Its receipt/owner protocol must resolve that original attempt first.
pub fn original_input_attempt_certainty(error: &anyhow::Error) -> Option<PersistenceCertainty> {
    if is_original_input_recovery_failure(error) {
        None
    } else {
        persistence_certainty(error)
    }
}

/// Preserve legacy untagged OCC retries, but never replay an ambiguous transaction.
pub fn retryable_state_transition_conflict(
    error: &anyhow::Error,
) -> Option<&crate::RuntimeStateTransitionConflict> {
    if persistence_certainty(error) == Some(PersistenceCertainty::Indeterminate) {
        return None;
    }
    error
        .downcast_ref::<crate::RuntimeStateTransitionConflict>()
        .filter(|conflict| conflict.retryable())
        .or_else(|| {
            error.chain().find_map(|source| {
                source
                    .downcast_ref::<crate::RuntimeStateTransitionConflict>()
                    .filter(|conflict| conflict.retryable())
            })
        })
}

pub fn mark_persistence_failure(
    error: anyhow::Error,
    certainty: PersistenceCertainty,
    phase: PersistenceFailurePhase,
    rollback_error: Option<String>,
) -> anyhow::Error {
    // A successful outer rollback cannot resolve an already ambiguous inner error.
    if persistence_certainty(&error) == Some(PersistenceCertainty::Indeterminate) {
        return error;
    }
    let failure = PersistenceFailure {
        certainty,
        phase,
        message: error.to_string(),
        rollback_error,
        operation: None,
        table: None,
        sqlite_extended_code: sqlite_extended_code(&error),
    };
    wrap_persistence_failure(error, failure)
}

pub fn sqlite_extended_code(error: &anyhow::Error) -> Option<i32> {
    error
        .chain()
        .find_map(|source| match source.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqliteFailure(failure, _)) => Some(failure.extended_code),
            _ => None,
        })
}

pub(crate) fn attach_write_context(
    error: anyhow::Error,
    operation: &'static str,
    table: &'static str,
) -> anyhow::Error {
    let Some(mut failure) = persistence_failure(&error).cloned() else {
        return error;
    };
    failure.operation.get_or_insert(operation);
    failure.table.get_or_insert(table);
    wrap_persistence_failure(error, failure)
}

fn should_embed_chained_failure(error: &anyhow::Error, failure: &PersistenceFailure) -> bool {
    failure.certainty == PersistenceCertainty::Indeterminate
        || matches!(
            error.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(_, _))
        )
        || error.is::<crate::RuntimeDbRetryableError>()
        || error.is::<crate::RuntimeStateTransitionConflict>()
        || error.chain().any(|source| {
            source.is::<ChainedPersistenceFailure>() || source.is::<OriginalInputRecoveryFailure>()
        })
}

struct DirectStorageContexts {
    sqlite: Option<rusqlite::Error>,
    retryable: Option<crate::RuntimeDbRetryableError>,
    conflict: Option<crate::RuntimeStateTransitionConflict>,
    reprepare: Option<crate::ReaderReprepareRequested>,
}

impl DirectStorageContexts {
    fn capture(original: &anyhow::Error) -> Self {
        let sqlite = match original.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqliteFailure(code, message)) => {
                Some(rusqlite::Error::SqliteFailure(*code, message.clone()))
            }
            _ => None,
        };
        Self {
            sqlite,
            retryable: original
                .downcast_ref::<crate::RuntimeDbRetryableError>()
                .cloned(),
            conflict: original
                .downcast_ref::<crate::RuntimeStateTransitionConflict>()
                .cloned(),
            reprepare: original
                .downcast_ref::<crate::ReaderReprepareRequested>()
                .cloned(),
        }
    }

    fn apply(self, mut target: anyhow::Error) -> anyhow::Error {
        if let Some(sqlite) = self.sqlite {
            target = target.context(sqlite);
        }
        if let Some(retryable) = self.retryable {
            target = target.context(retryable);
        }
        if let Some(conflict) = self.conflict {
            target = target.context(conflict);
        }
        if let Some(reprepare) = self.reprepare {
            target = target.context(reprepare);
        }
        target
    }
}

fn wrap_persistence_failure(error: anyhow::Error, failure: PersistenceFailure) -> anyhow::Error {
    if !should_embed_chained_failure(&error, &failure) {
        return error.context(failure);
    }
    let direct_contexts = DirectStorageContexts::capture(&error);
    let chained = direct_contexts.apply(anyhow::Error::new(ChainedPersistenceFailure {
        failure: failure.clone(),
        source: error,
    }));
    chained.context(failure)
}

#[cfg(test)]
mod tests;
