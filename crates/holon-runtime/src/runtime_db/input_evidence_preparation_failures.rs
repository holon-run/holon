//! Per-scope tracking of input-evidence preparation and prepared-input storage
//! failures so unprepared read boundaries report the actual underlying cause
//! (kind, SQLite/I/O code, attempt count, timestamp) and owning agent/scope
//! instead of a generic "has not been prepared" invariant.

use std::{collections::HashMap, fmt, sync::Mutex};

use chrono::{DateTime, SecondsFormat, Utc};
use holon_domain::sanitize_runtime_error_text;

use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    runtime_db::{
        connection::{is_retryable_db_error, is_sqlite_full, is_sqlite_locked},
        persistence::{persistence_certainty, sqlite_extended_code},
        PersistenceCertainty, PersistenceFailure, RuntimeDbProtectionError,
        RuntimeDbRetryableError,
    },
};

use super::InputEvidenceSnapshotError;

const MAX_TRACKED_SCOPES: usize = 1024;
const MAX_CAUSE_SUMMARY_CHARS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputPreparationFailureKind {
    StorageWrite,
    StorageRead,
    Io,
    Other,
}

impl InputPreparationFailureKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::StorageWrite => "storage write error",
            Self::StorageRead => "storage read error",
            Self::Io => "I/O error",
            Self::Other => "preparation error",
        }
    }

    pub(crate) fn code_slug(self) -> &'static str {
        match self {
            Self::StorageWrite => "storage_write",
            Self::StorageRead => "storage_read",
            Self::Io => "io",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputPreparationFailure {
    pub(crate) kind: InputPreparationFailureKind,
    pub(crate) operation: Option<String>,
    pub(crate) sqlite_code: Option<i32>,
    pub(crate) sqlite_extended_code: Option<i32>,
    pub(crate) io_kind: Option<String>,
    pub(crate) os_error: Option<i32>,
    pub(crate) cause_summary: String,
    pub(crate) retryable: bool,
    pub(crate) attempts: u64,
    pub(crate) last_failed_at: DateTime<Utc>,
}

impl InputPreparationFailure {
    /// Extract a preparation failure only when `error` represents an underlying
    /// storage, SQLite, persistence, or I/O fault during a prepared-input write.
    /// Business-logic conflicts and validation rejections return `None`.
    pub(crate) fn from_storage_write_error(
        error: &anyhow::Error,
        operation: Option<&str>,
        at: DateTime<Utc>,
    ) -> Option<Self> {
        if is_non_environmental_domain_error(error) {
            return None;
        }
        let is_storage_or_io = error.chain().any(|source| {
            source.downcast_ref::<rusqlite::Error>().is_some()
                || source.downcast_ref::<RuntimeDbRetryableError>().is_some()
                || source.downcast_ref::<RuntimeDbProtectionError>().is_some()
                || source.downcast_ref::<std::io::Error>().is_some()
                || source.downcast_ref::<PersistenceFailure>().is_some()
        }) || sqlite_extended_code(error).is_some();
        if !is_storage_or_io {
            return None;
        }
        Some(Self::extract(
            error,
            InputPreparationFailureKind::StorageWrite,
            operation,
            at,
        ))
    }

    /// Extract a preparation failure from an explicit input-evidence preparation
    /// or post-commit rebuild path. Skips retired-scope and unprepared-domain
    /// sentinels so a read-side sentinel never overwrites a real cause.
    pub(crate) fn from_preparation_error(
        error: &anyhow::Error,
        default_kind: InputPreparationFailureKind,
        operation: Option<&str>,
        at: DateTime<Utc>,
    ) -> Option<Self> {
        if error.chain().any(|source| {
            matches!(
                source.downcast_ref::<InputEvidenceSnapshotError>(),
                Some(
                    InputEvidenceSnapshotError::RetiredScope
                        | InputEvidenceSnapshotError::NotPreparedYet { .. }
                        | InputEvidenceSnapshotError::PreparationFailed { .. }
                )
            )
        }) {
            return None;
        }
        Some(Self::extract(error, default_kind, operation, at))
    }

    fn extract(
        error: &anyhow::Error,
        default_kind: InputPreparationFailureKind,
        operation: Option<&str>,
        at: DateTime<Utc>,
    ) -> Self {
        let indeterminate =
            persistence_certainty(error) == Some(PersistenceCertainty::Indeterminate);
        let operation = operation
            .map(str::trim)
            .filter(|op| !op.is_empty())
            .map(|op| truncate_summary(&sanitize_runtime_error_text(op)));

        if let Some(sqlite_err) = error
            .chain()
            .find_map(|source| source.downcast_ref::<rusqlite::Error>())
        {
            let (sqlite_code, sqlite_ext, summary, retryable) = match sqlite_err {
                rusqlite::Error::SqliteFailure(ffi_err, message) => {
                    let ext = ffi_err.extended_code;
                    let base = ext & 0xff;
                    let raw = message
                        .as_deref()
                        .filter(|msg| !msg.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| ffi_err.to_string());
                    let transient_sqlite = is_sqlite_full(sqlite_err)
                        || is_sqlite_locked(sqlite_err)
                        || matches!(
                            ffi_err.code,
                            rusqlite::ErrorCode::SystemIoFailure
                                | rusqlite::ErrorCode::OperationInterrupted
                        );
                    (
                        Some(base),
                        Some(ext),
                        truncate_summary(&sanitize_runtime_error_text(&raw)),
                        !indeterminate && (transient_sqlite || is_retryable_db_error(error)),
                    )
                }
                other => {
                    let ext = sqlite_extended_code(error);
                    (
                        ext.map(|code| code & 0xff),
                        ext,
                        truncate_summary(&sanitize_runtime_error_text(&other.to_string())),
                        !indeterminate && is_retryable_db_error(error),
                    )
                }
            };
            return Self {
                kind: default_kind,
                operation,
                sqlite_code,
                sqlite_extended_code: sqlite_ext,
                io_kind: None,
                os_error: None,
                cause_summary: summary,
                retryable,
                attempts: 1,
                last_failed_at: at,
            };
        }

        if let Some(ext) = sqlite_extended_code(error) {
            let base = ext & 0xff;
            let retryable = !indeterminate
                && (matches!(
                    base,
                    rusqlite::ffi::SQLITE_FULL
                        | rusqlite::ffi::SQLITE_BUSY
                        | rusqlite::ffi::SQLITE_LOCKED
                        | rusqlite::ffi::SQLITE_IOERR
                ) || is_retryable_db_error(error));
            return Self {
                kind: default_kind,
                operation,
                sqlite_code: Some(base),
                sqlite_extended_code: Some(ext),
                io_kind: None,
                os_error: None,
                cause_summary: truncate_summary(&sanitize_runtime_error_text(&error.to_string())),
                retryable,
                attempts: 1,
                last_failed_at: at,
            };
        }

        if let Some(io_err) = error
            .chain()
            .find_map(|source| source.downcast_ref::<std::io::Error>())
        {
            let os_error = io_err.raw_os_error();
            let retryable = !indeterminate
                && (matches!(
                    io_err.kind(),
                    std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                ) || is_enospc(os_error));
            return Self {
                kind: InputPreparationFailureKind::Io,
                operation,
                sqlite_code: None,
                sqlite_extended_code: None,
                io_kind: Some(format!("{:?}", io_err.kind())),
                os_error,
                cause_summary: truncate_summary(&sanitize_runtime_error_text(&io_err.to_string())),
                retryable,
                attempts: 1,
                last_failed_at: at,
            };
        }

        if let Some(prot_err) = error
            .chain()
            .find_map(|source| source.downcast_ref::<RuntimeDbProtectionError>())
        {
            return Self {
                kind: default_kind,
                operation,
                sqlite_code: None,
                sqlite_extended_code: None,
                io_kind: None,
                os_error: None,
                cause_summary: truncate_summary(&sanitize_runtime_error_text(
                    &prot_err.to_string(),
                )),
                retryable: false,
                attempts: 1,
                last_failed_at: at,
            };
        }

        if let Some(retryable_err) = error
            .chain()
            .find_map(|source| source.downcast_ref::<RuntimeDbRetryableError>())
        {
            return Self {
                kind: default_kind,
                operation: operation.or_else(|| Some(retryable_err.operation().to_owned())),
                sqlite_code: None,
                sqlite_extended_code: None,
                io_kind: None,
                os_error: None,
                cause_summary: truncate_summary(&sanitize_runtime_error_text(
                    &retryable_err.to_string(),
                )),
                retryable: !indeterminate,
                attempts: 1,
                last_failed_at: at,
            };
        }

        Self {
            kind: default_kind,
            operation,
            sqlite_code: None,
            sqlite_extended_code: None,
            io_kind: None,
            os_error: None,
            cause_summary: truncate_summary(&sanitize_runtime_error_text(&error.to_string())),
            retryable: !indeterminate && is_retryable_db_error(error),
            attempts: 1,
            last_failed_at: at,
        }
    }
}

impl fmt::Display for InputPreparationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (", self.kind.as_str())?;
        if let Some(base) = self.sqlite_code {
            match self.sqlite_extended_code {
                Some(ext) if ext != base => {
                    write!(f, "sqlite code {base}/{ext}: {}", self.cause_summary)?;
                }
                _ => {
                    write!(f, "sqlite code {base}: {}", self.cause_summary)?;
                }
            }
        } else if let Some(io_kind) = self.io_kind.as_deref() {
            if let Some(os_error) = self.os_error {
                write!(f, "{io_kind}, os error {os_error}: {}", self.cause_summary)?;
            } else {
                write!(f, "{io_kind}: {}", self.cause_summary)?;
            }
        } else {
            write!(f, "{}", self.cause_summary)?;
        }
        write!(f, ")")?;
        if let Some(operation) = self.operation.as_deref() {
            write!(f, ", op={operation}")?;
        }
        write!(
            f,
            ", attempts={}, last at {}",
            self.attempts,
            self.last_failed_at
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct InputPreparationFailureTracker {
    entries: Mutex<HashMap<(String, u64), InputPreparationFailure>>,
}

impl InputPreparationFailureTracker {
    pub(crate) fn record(&self, scope: &InputEvidenceScope, failure: InputPreparationFailure) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (scope.agent_id.clone(), scope.identity_incarnation);
        if let Some(existing) = entries.get_mut(&key) {
            let attempts = existing.attempts.saturating_add(failure.attempts.max(1));
            *existing = InputPreparationFailure {
                attempts,
                ..failure
            };
            return;
        }
        if entries.len() >= MAX_TRACKED_SCOPES {
            if let Some(oldest_key) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_failed_at)
                .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest_key);
            }
        }
        entries.insert(
            key,
            InputPreparationFailure {
                attempts: failure.attempts.max(1),
                ..failure
            },
        );
    }

    pub(crate) fn latest(&self, scope: &InputEvidenceScope) -> Option<InputPreparationFailure> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries
            .get(&(scope.agent_id.clone(), scope.identity_incarnation))
            .cloned()
    }

    pub(crate) fn clear(&self, scope: &InputEvidenceScope) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.remove(&(scope.agent_id.clone(), scope.identity_incarnation));
    }

    pub(crate) fn clear_write_failure(&self, scope: &InputEvidenceScope) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (scope.agent_id.clone(), scope.identity_incarnation);
        if entries
            .get(&key)
            .is_some_and(|entry| entry.kind == InputPreparationFailureKind::StorageWrite)
        {
            entries.remove(&key);
        }
    }

    pub(crate) fn clear_agent(&self, agent_id: &str) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|(entry_agent, _), _| entry_agent != agent_id);
    }
}

fn is_non_environmental_domain_error(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<InputEvidenceSnapshotError>()
            .is_some()
            || source
                .downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
                .is_some()
            || source
                .downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>()
                .is_some()
            || source
                .downcast_ref::<crate::runtime_db::work_snapshot::WorkSnapshotError>()
                .is_some()
            || source
                .downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>()
                .is_some()
    })
}

fn is_enospc(os_error: Option<i32>) -> bool {
    // POSIX ENOSPC is 28 on Linux and macOS; Windows ERROR_DISK_FULL is 112.
    matches!(os_error, Some(28 | 112))
}

fn truncate_summary(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_CAUSE_SUMMARY_CHARS {
        return trimmed.to_owned();
    }
    let mut out = String::with_capacity(MAX_CAUSE_SUMMARY_CHARS + 3);
    for ch in trimmed.chars().take(MAX_CAUSE_SUMMARY_CHARS) {
        out.push(ch);
    }
    out.push_str("...");
    out
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_preparation_failures/tests.rs"]
mod tests;
