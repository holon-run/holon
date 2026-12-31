use std::{
    error::Error as StdError,
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct RuntimeDbRetryableError {
    operation: &'static str,
    path: PathBuf,
    source: String,
    sqlite_code: Option<i32>,
    sqlite_extended_code: Option<i32>,
}

/// Sanitized operation and phase evidence for a runtime database read.
///
/// This marker is intentionally separate from the SQLite error so callers can
/// expose where a read failed without exposing SQL text or database contents.
#[derive(Debug, Clone, Copy)]
pub struct RuntimeDbReadContext {
    operation: &'static str,
    phase: &'static str,
}

impl RuntimeDbReadContext {
    pub fn new(operation: &'static str, phase: &'static str) -> Self {
        Self { operation, phase }
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn phase(&self) -> &'static str {
        self.phase
    }
}

impl fmt::Display for RuntimeDbReadContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "runtime db read {} ({})",
            self.operation, self.phase
        )
    }
}

impl StdError for RuntimeDbReadContext {}

impl RuntimeDbRetryableError {
    pub fn new(operation: &'static str, path: &Path, source: impl fmt::Display) -> Self {
        Self {
            operation,
            path: path.to_path_buf(),
            source: source.to_string(),
            sqlite_code: None,
            sqlite_extended_code: None,
        }
    }

    pub fn new_with_error(operation: &'static str, path: &Path, source: &anyhow::Error) -> Self {
        let sqlite_extended_code = crate::persistence::sqlite_extended_code(source);
        Self {
            operation,
            path: path.to_path_buf(),
            source: source.to_string(),
            sqlite_code: sqlite_extended_code.map(|code| code & 0xff),
            sqlite_extended_code,
        }
    }

    pub fn with_sqlite_codes(mut self, code: Option<i32>, extended_code: Option<i32>) -> Self {
        self.sqlite_code = code;
        self.sqlite_extended_code = extended_code;
        self
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn sqlite_code(&self) -> Option<i32> {
        self.sqlite_code
    }

    pub fn sqlite_extended_code(&self) -> Option<i32> {
        self.sqlite_extended_code
    }
}

impl fmt::Display for RuntimeDbRetryableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "retryable runtime db error while {} for {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl StdError for RuntimeDbRetryableError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDbProtectionError {
    path: PathBuf,
    evidence: String,
}

impl RuntimeDbProtectionError {
    pub fn new(path: &Path, evidence: impl Into<String>) -> Self {
        Self {
            path: path.to_path_buf(),
            evidence: evidence.into(),
        }
    }

    pub fn evidence(&self) -> &str {
        &self.evidence
    }
}

impl fmt::Display for RuntimeDbProtectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "runtime database is quarantined after sidecar protection failed for {}: {}; preserve the database, WAL, SHM, and open-FD evidence, then restart or perform offline recovery",
            self.path.display(),
            self.evidence
        )
    }
}

impl StdError for RuntimeDbProtectionError {}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDbProtectionState {
    Starting,
    Protected,
    Unsupported,
    Quarantined,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeDbProtectionStatus {
    pub state: RuntimeDbProtectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

impl RuntimeDbProtectionStatus {
    pub fn is_healthy(&self) -> bool {
        self.state != RuntimeDbProtectionState::Quarantined
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeStateTransitionConflict {
    domain: &'static str,
    record_id: String,
    code: &'static str,
    existing_status: String,
    incoming_status: String,
    expected_revision: Option<u64>,
    actual_revision: Option<u64>,
    retryable: bool,
}

impl RuntimeStateTransitionConflict {
    pub fn new(
        domain: &'static str,
        record_id: impl Into<String>,
        existing_status: impl Into<String>,
        incoming_status: impl Into<String>,
    ) -> Self {
        Self {
            domain,
            record_id: record_id.into(),
            code: "state_transition_conflict",
            existing_status: existing_status.into(),
            incoming_status: incoming_status.into(),
            expected_revision: None,
            actual_revision: None,
            retryable: false,
        }
    }

    pub fn revision(
        record_id: impl Into<String>,
        code: &'static str,
        expected_revision: Option<u64>,
        actual_revision: Option<u64>,
        retryable: bool,
    ) -> Self {
        Self {
            domain: "work_item",
            record_id: record_id.into(),
            code,
            existing_status: actual_revision
                .map_or_else(|| "missing".to_string(), |revision| revision.to_string()),
            incoming_status: expected_revision
                .map_or_else(|| "none".to_string(), |revision| revision.to_string()),
            expected_revision,
            actual_revision,
            retryable,
        }
    }

    pub fn concurrent_mutation(domain: &'static str, record_id: impl Into<String>) -> Self {
        Self {
            domain,
            record_id: record_id.into(),
            code: "revision_conflict",
            existing_status: "changed".into(),
            incoming_status: "expected_snapshot".into(),
            expected_revision: None,
            actual_revision: None,
            retryable: true,
        }
    }

    pub fn domain(&self) -> &'static str {
        self.domain
    }

    pub fn record_id(&self) -> &str {
        &self.record_id
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn existing_status(&self) -> &str {
        &self.existing_status
    }

    pub fn incoming_status(&self) -> &str {
        &self.incoming_status
    }

    pub fn expected_revision(&self) -> Option<u64> {
        self.expected_revision
    }

    pub fn actual_revision(&self) -> Option<u64> {
        self.actual_revision
    }

    pub fn retryable(&self) -> bool {
        self.retryable
    }
}

impl fmt::Display for RuntimeStateTransitionConflict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.expected_revision.is_some() || self.actual_revision.is_some() {
            write!(
                formatter,
                "{} for {} {}: expected revision {:?}, actual revision {:?}",
                self.code,
                self.domain,
                self.record_id,
                self.expected_revision,
                self.actual_revision
            )
        } else {
            write!(
                formatter,
                "conflicting {} transition for {}: {} -> {}",
                self.domain, self.record_id, self.existing_status, self.incoming_status
            )
        }
    }
}

impl StdError for RuntimeStateTransitionConflict {}

/// A write callback asked the caller to reprepare shared read state on a
/// reader and re-enter before any business SQL ran. This is control flow, not
/// a write failure: the transaction rolled back definitely-uncommitted and
/// the writer was released. The layer that owns the bounded reprepare
/// attempts decides whether the attempt is intermediate (quiet retry) or
/// terminal (explicit alert); storage only classifies the outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderReprepareRequested {
    domain: &'static str,
}

impl ReaderReprepareRequested {
    pub fn new(domain: &'static str) -> Self {
        Self { domain }
    }

    pub fn domain(&self) -> &'static str {
        self.domain
    }
}

impl fmt::Display for ReaderReprepareRequested {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} write baseline requires reader reprepare before business SQL",
            self.domain
        )
    }
}

impl StdError for ReaderReprepareRequested {}
