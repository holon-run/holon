//! Typed post-commit derived-domain publication evidence, safety classification,
//! and sanitized diagnostics for startup recovery (#5593).

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::runtime::mutation_owner::MutationOwnerError;
use crate::runtime::resident_input_evidence::{
    InputEvidenceReadError, InputEvidenceScope, InputQueryError,
};
use crate::runtime::resident_scheduling::SchedulingReadError;
use crate::runtime::resident_task::TaskReadError;
use crate::runtime::resident_work::WorkReadError;
use crate::runtime_db::{
    input_evidence_snapshot::InputEvidenceSnapshotError, persistence_certainty,
    scheduling_snapshot::SchedulingSnapshotError, task_snapshot::TaskSnapshotError,
    work_snapshot::WorkSnapshotError, PersistenceCertainty,
};

use super::RuntimeMutationIdentityRetired;

/// Typed consistency mismatch observed during in-place post-commit rebuild
/// when authoritative SQLite state or scope no longer matches the committed root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("committed rebuild authoritative state or binding mismatch")]
pub(crate) struct CommittedRebuildStateMismatch;

/// Typed notification integrity mismatch when committed audit events cannot be
/// qualified against authoritative `Current` records during rebuild.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("committed rebuild notification qualification failed")]
pub(crate) struct CommittedNotificationQualificationMismatch;

/// Commit certainty carried by a post-commit publication failure.
/// Distinct from `PersistenceCertainty::DefinitelyNotCommitted` and `Indeterminate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommittedPublicationCertainty {
    ConfirmedCommitted,
    #[cfg_attr(not(any(test, feature = "http-test-support")), allow(dead_code))]
    Unknown,
}

impl CommittedPublicationCertainty {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ConfirmedCommitted => "confirmed_committed",
            Self::Unknown => "unknown",
        }
    }
}

/// Phase in which a post-commit derived-domain publication failure occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CommittedPublicationPhase {
    DerivedDomainInstall,
    DerivedDomainRebuild,
    KnownGroupPublication,
    StartupQuarantineFencing,
}

impl CommittedPublicationPhase {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::DerivedDomainInstall => "derived_domain_install",
            Self::DerivedDomainRebuild => "derived_domain_rebuild",
            Self::KnownGroupPublication => "known_group_publication",
            Self::StartupQuarantineFencing => "startup_quarantine_fencing",
        }
    }
}

/// Derived domain participating in post-commit installation or rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CommittedPublicationDomain {
    SchedulerEvents,
    CurrentReadWrites,
    Episodes,
    InputEvidence,
    Work,
    Task,
    Scheduling,
}

impl CommittedPublicationDomain {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SchedulerEvents => "scheduler_events",
            Self::CurrentReadWrites => "current_read_writes",
            Self::Episodes => "episodes",
            Self::InputEvidence => "input_evidence",
            Self::Work => "work",
            Self::Task => "task",
            Self::Scheduling => "scheduling",
        }
    }

    /// True only for derived domains that support authoritative in-place
    /// rebuild from SQLite. `SchedulerEvents` can only fail via a cross-scope
    /// ACK and is never rebuildable.
    pub(crate) fn is_rebuildable_domain(self) -> bool {
        !matches!(self, Self::SchedulerEvents)
    }
}

/// Explicit typed reason why a post-commit publication failure cannot be
/// rebuilt in place or isolated as a single-agent quarantine (#4713, #5593).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommittedPublicationUnsafeReason {
    CrossScopeAck,
    IdentityOrBindingMismatch,
    SharedStorageOrSystemError,
    MultiScopeReservationGroup,
    ObligationOrNotificationIntegrity,
    UnknownCommitOutcome,
    FencingFailed,
}

impl CommittedPublicationUnsafeReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::CrossScopeAck => "cross_scope_ack",
            Self::IdentityOrBindingMismatch => "identity_or_binding_mismatch",
            Self::SharedStorageOrSystemError => "shared_storage_or_system_error",
            Self::MultiScopeReservationGroup => "multi_scope_reservation_group",
            Self::ObligationOrNotificationIntegrity => "obligation_or_notification_integrity",
            Self::UnknownCommitOutcome => "unknown_commit_outcome",
            Self::FencingFailed => "fencing_failed",
        }
    }
}

/// Per-domain recoverability classification. Never derived from free-form error strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommittedPublicationDomainSafety {
    RebuildableFromAuthoritativeFacts,
    Unsafe(CommittedPublicationUnsafeReason),
}

/// Outcome of the at-most-once startup in-place derived-domain rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommittedPublicationRebuildOutcome {
    NotAttempted,
    Succeeded,
    Failed,
    SkippedUnsafe,
    SkippedBudgetExhausted,
}

impl CommittedPublicationRebuildOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotAttempted => "not_attempted",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::SkippedUnsafe => "skipped_unsafe",
            Self::SkippedBudgetExhausted => "skipped_budget_exhausted",
        }
    }
}

/// One derived-domain failure recorded during a committed transition's
/// post-commit publication step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommittedDomainFailure {
    pub domain: CommittedPublicationDomain,
    pub safety: CommittedPublicationDomainSafety,
    /// Fixed allowlisted reason code — never raw payloads, credentials, or unfiltered text.
    pub reason_code: &'static str,
}

/// Scope and reservation-group evidence captured at the commit boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommittedPublicationScopeEvidence {
    pub primary_agent_id: String,
    pub primary_incarnation: u64,
    pub owner_epoch: u64,
    pub operation_id: String,
    pub reservation_count: usize,
    pub has_cross_scope_effects: bool,
}

impl CommittedPublicationScopeEvidence {
    pub(crate) fn is_single_scope_for(&self, agent_id: &str, incarnation: u64) -> bool {
        self.reservation_count == 1
            && !self.has_cross_scope_effects
            && self.primary_agent_id == agent_id
            && self.primary_incarnation == incarnation
    }
}

/// Sanitized summary carried into `AgentStartupQuarantine` and structured logs
/// without retaining raw error text, payloads, or credentials. Preserves the
/// original commit-group scope and per-domain evidence so fencing escalation
/// never loses diagnostic attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommittedPublicationSanitizedSummary {
    pub commit_certainty: CommittedPublicationCertainty,
    pub phase: CommittedPublicationPhase,
    pub scope: CommittedPublicationScopeEvidence,
    pub failures: Vec<CommittedDomainFailure>,
    pub domains: Vec<CommittedPublicationDomain>,
    pub rebuild_attempts: u8,
    pub rebuild_outcome: CommittedPublicationRebuildOutcome,
    pub reason_chain: Vec<&'static str>,
}

impl CommittedPublicationSanitizedSummary {
    pub(crate) fn domains_csv(&self) -> String {
        self.domains
            .iter()
            .map(|domain| domain.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(crate) fn into_fencing_hard_error(self) -> CommittedPublicationRequiresPreparation {
        let mut reason_chain = self.reason_chain;
        if !reason_chain.contains(&"startup_quarantine_fencing_failed") {
            reason_chain.push("startup_quarantine_fencing_failed");
        }
        CommittedPublicationRequiresPreparation {
            commit_certainty: self.commit_certainty,
            phase: CommittedPublicationPhase::StartupQuarantineFencing,
            scope: self.scope,
            failures: self.failures,
            rebuild_attempts: self.rebuild_attempts,
            rebuild_outcome: self.rebuild_outcome,
            unsafe_reason: Some(CommittedPublicationUnsafeReason::FencingFailed),
            obligations_preserved: false,
            reason_chain,
        }
    }
}

/// Typed error returned when SQL committed, authoritative facts and obligations
/// were recorded, and derived-domain publication could not complete.
///
/// The `Display` text stays static and non-sensitive, preserving the existing
/// contract string while never echoing raw inner error messages, payloads, or
/// credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("runtime mutation committed; input publication requires preparation")]
pub(crate) struct CommittedPublicationRequiresPreparation {
    pub commit_certainty: CommittedPublicationCertainty,
    pub phase: CommittedPublicationPhase,
    pub scope: CommittedPublicationScopeEvidence,
    pub failures: Vec<CommittedDomainFailure>,
    pub rebuild_attempts: u8,
    pub rebuild_outcome: CommittedPublicationRebuildOutcome,
    pub unsafe_reason: Option<CommittedPublicationUnsafeReason>,
    pub obligations_preserved: bool,
    pub reason_chain: Vec<&'static str>,
}

impl CommittedPublicationRequiresPreparation {
    /// True only when all conditions for single-agent post-commit startup
    /// quarantine hold: confirmed commit, proven single `(agent_id, incarnation)`
    /// scope, all failed domains rebuildable from authoritative facts, no
    /// unsafe/shared/system reason, and all post-commit obligations preserved.
    pub(crate) fn is_post_commit_quarantine_eligible(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> bool {
        self.commit_certainty == CommittedPublicationCertainty::ConfirmedCommitted
            && self.unsafe_reason.is_none()
            && self.obligations_preserved
            && self.scope.is_single_scope_for(agent_id, incarnation)
            && !self.failures.is_empty()
            && self.failures.iter().all(|failure| {
                failure.safety
                    == CommittedPublicationDomainSafety::RebuildableFromAuthoritativeFacts
            })
    }

    pub(crate) fn unique_domains(&self) -> Vec<CommittedPublicationDomain> {
        let mut set = BTreeSet::new();
        for failure in &self.failures {
            set.insert(failure.domain);
        }
        set.into_iter().collect()
    }

    pub(crate) fn domains_csv(&self) -> String {
        self.unique_domains()
            .into_iter()
            .map(CommittedPublicationDomain::as_str)
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(crate) fn sanitized_summary(&self) -> CommittedPublicationSanitizedSummary {
        CommittedPublicationSanitizedSummary {
            commit_certainty: self.commit_certainty,
            phase: self.phase,
            scope: self.scope.clone(),
            failures: self.failures.clone(),
            domains: self.unique_domains(),
            rebuild_attempts: self.rebuild_attempts,
            rebuild_outcome: self.rebuild_outcome,
            reason_chain: self.reason_chain.clone(),
        }
    }
}

/// Classify whether an underlying error represents a shared storage/system,
/// unknown-commit, or identity/binding integrity failure using strictly typed
/// error checks (never substring matching on arbitrary error text).
pub(crate) fn classify_error_unsafe_reason(
    error: &anyhow::Error,
) -> Option<CommittedPublicationUnsafeReason> {
    if persistence_certainty(error) == Some(PersistenceCertainty::Indeterminate)
        || error.chain().any(|source| {
            source
                .downcast_ref::<super::StateMutationReconcileUnknownError>()
                .is_some()
        })
    {
        return Some(CommittedPublicationUnsafeReason::UnknownCommitOutcome);
    }
    if holon_storage::persistence::persistence_failure(error).is_some()
        || holon_storage::persistence::retryable_db_error(error).is_some()
        || error
            .chain()
            .any(|source| source.downcast_ref::<rusqlite::Error>().is_some())
        || error
            .chain()
            .any(|source| source.downcast_ref::<std::io::Error>().is_some())
    {
        return Some(CommittedPublicationUnsafeReason::SharedStorageOrSystemError);
    }
    if error.chain().any(|source| {
        source
            .downcast_ref::<CommittedNotificationQualificationMismatch>()
            .is_some()
    }) {
        return Some(CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity);
    }
    if error.chain().any(|source| {
        source
            .downcast_ref::<RuntimeMutationIdentityRetired>()
            .is_some()
    }) || error.chain().any(|source| {
        source
            .downcast_ref::<CommittedRebuildStateMismatch>()
            .is_some()
    }) || error
        .chain()
        .any(|source| source.downcast_ref::<MutationOwnerError>().is_some())
        || error.chain().any(|source| {
            matches!(
                source.downcast_ref::<InputEvidenceSnapshotError>(),
                Some(InputEvidenceSnapshotError::RetiredScope)
            ) || matches!(
                source.downcast_ref::<WorkSnapshotError>(),
                Some(WorkSnapshotError::RetiredScope)
            ) || matches!(
                source.downcast_ref::<TaskSnapshotError>(),
                Some(TaskSnapshotError::RetiredScope)
            ) || matches!(
                source.downcast_ref::<SchedulingSnapshotError>(),
                Some(SchedulingSnapshotError::RetiredScope)
            )
        })
    {
        return Some(CommittedPublicationUnsafeReason::IdentityOrBindingMismatch);
    }
    None
}

/// Map a domain failure to a fixed allowlisted static reason code.
/// Never echoes raw error strings, payloads, or credentials.
pub(crate) fn classify_domain_reason_code(
    domain: CommittedPublicationDomain,
    safety: CommittedPublicationDomainSafety,
    error: Option<&anyhow::Error>,
) -> &'static str {
    if let CommittedPublicationDomainSafety::Unsafe(reason) = safety {
        return match (domain, reason) {
            (
                CommittedPublicationDomain::SchedulerEvents,
                CommittedPublicationUnsafeReason::CrossScopeAck,
            ) => "scheduler_events_cross_scope_ack",
            (
                CommittedPublicationDomain::CurrentReadWrites,
                CommittedPublicationUnsafeReason::CrossScopeAck,
            ) => "current_read_writes_cross_scope_ack",
            (
                CommittedPublicationDomain::CurrentReadWrites,
                CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity,
            ) => "current_notification_qualification_failed",
            (
                CommittedPublicationDomain::Episodes,
                CommittedPublicationUnsafeReason::CrossScopeAck,
            ) => "episodes_cross_scope_ack",
            (
                CommittedPublicationDomain::InputEvidence,
                CommittedPublicationUnsafeReason::CrossScopeAck,
            ) => "input_evidence_cross_scope_ack",
            (CommittedPublicationDomain::Work, CommittedPublicationUnsafeReason::CrossScopeAck) => {
                "work_cross_scope_ack"
            }
            (CommittedPublicationDomain::Task, CommittedPublicationUnsafeReason::CrossScopeAck) => {
                "task_cross_scope_ack"
            }
            (
                CommittedPublicationDomain::Scheduling,
                CommittedPublicationUnsafeReason::CrossScopeAck,
            ) => "scheduling_cross_scope_ack",
            (_, CommittedPublicationUnsafeReason::SharedStorageOrSystemError) => {
                "shared_storage_or_system_error"
            }
            (_, CommittedPublicationUnsafeReason::IdentityOrBindingMismatch) => {
                "identity_or_binding_mismatch"
            }
            (_, CommittedPublicationUnsafeReason::MultiScopeReservationGroup) => {
                "multi_scope_reservation_group"
            }
            (_, CommittedPublicationUnsafeReason::ObligationOrNotificationIntegrity) => {
                "obligation_or_notification_integrity"
            }
            (_, CommittedPublicationUnsafeReason::UnknownCommitOutcome) => "unknown_commit_outcome",
            (_, CommittedPublicationUnsafeReason::FencingFailed) => "fencing_failed",
        };
    }

    if let Some(err) = error {
        if err
            .chain()
            .any(|source| source.downcast_ref::<WorkReadError>().is_some())
        {
            return "work_projection_needs_preparation";
        }
        if err
            .chain()
            .any(|source| source.downcast_ref::<TaskReadError>().is_some())
        {
            return "task_projection_needs_preparation";
        }
        if err
            .chain()
            .any(|source| source.downcast_ref::<SchedulingReadError>().is_some())
        {
            return "scheduling_projection_needs_preparation";
        }
        if err.chain().any(|source| {
            source.downcast_ref::<InputEvidenceReadError>().is_some()
                || source.downcast_ref::<InputQueryError>().is_some()
                || source
                    .downcast_ref::<InputEvidenceSnapshotError>()
                    .is_some()
        }) {
            return "input_evidence_projection_needs_preparation";
        }
    }

    match domain {
        CommittedPublicationDomain::SchedulerEvents => "scheduler_events_projection_mismatch",
        CommittedPublicationDomain::CurrentReadWrites => "current_read_writes_projection_mismatch",
        CommittedPublicationDomain::Episodes => "episodes_projection_mismatch",
        CommittedPublicationDomain::InputEvidence => "input_evidence_delta_install_failed",
        CommittedPublicationDomain::Work => "work_delta_install_failed",
        CommittedPublicationDomain::Task => "task_delta_install_failed",
        CommittedPublicationDomain::Scheduling => "scheduling_delta_install_failed",
    }
}

/// Build a deduplicated, bounded static reason chain from phase, domain failures,
/// rebuild outcome, and any unsafe reason.
pub(crate) fn build_reason_chain(
    phase: CommittedPublicationPhase,
    failures: &[CommittedDomainFailure],
    rebuild_outcome: CommittedPublicationRebuildOutcome,
    unsafe_reason: Option<CommittedPublicationUnsafeReason>,
    extra_codes: &[&'static str],
) -> Vec<&'static str> {
    let mut chain = Vec::new();
    let mut push_unique = |code: &'static str| {
        if !chain.contains(&code) && chain.len() < 12 {
            chain.push(code);
        }
    };
    push_unique(phase.as_str());
    for failure in failures {
        push_unique(failure.reason_code);
    }
    match rebuild_outcome {
        CommittedPublicationRebuildOutcome::NotAttempted => {}
        CommittedPublicationRebuildOutcome::Succeeded => push_unique("in_place_rebuild_succeeded"),
        CommittedPublicationRebuildOutcome::Failed => push_unique("in_place_rebuild_failed"),
        CommittedPublicationRebuildOutcome::SkippedUnsafe => {
            push_unique("in_place_rebuild_skipped_unsafe")
        }
        CommittedPublicationRebuildOutcome::SkippedBudgetExhausted => {
            push_unique("in_place_rebuild_budget_exhausted")
        }
    }
    if let Some(reason) = unsafe_reason {
        push_unique(reason.as_str());
    }
    for code in extra_codes {
        push_unique(code);
    }
    chain
}

/// Test-only real SQL post-commit fault-injection hooks (#5593).
#[cfg(any(test, feature = "http-test-support"))]
#[derive(Debug, Clone)]
pub enum PostCommitInjectedDomainFault {
    /// Fail one derived domain after SQL commit with a local rebuildable error
    /// carrying an optional raw sensitive marker to verify log redaction.
    LocalDomain {
        domain: CommittedPublicationDomainTag,
        raw_error_message: String,
    },
    /// Fail one derived domain with a cross-scope ACK fault (unsafe).
    CrossScopeAck {
        domain: CommittedPublicationDomainTag,
        raw_error_message: String,
    },
    /// Inject an unknown/indeterminate commit certainty after SQL commit (unsafe).
    UnknownCommitOutcome { raw_error_message: String },
    /// Inject a shared storage/SQLite error after SQL commit (unsafe).
    SharedStorageError { raw_error_message: String },
}

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedPublicationDomainTag {
    SchedulerEvents,
    CurrentReadWrites,
    Episodes,
    InputEvidence,
    Work,
    Task,
    Scheduling,
}

#[cfg(any(test, feature = "http-test-support"))]
impl From<CommittedPublicationDomainTag> for CommittedPublicationDomain {
    fn from(tag: CommittedPublicationDomainTag) -> Self {
        match tag {
            CommittedPublicationDomainTag::SchedulerEvents => Self::SchedulerEvents,
            CommittedPublicationDomainTag::CurrentReadWrites => Self::CurrentReadWrites,
            CommittedPublicationDomainTag::Episodes => Self::Episodes,
            CommittedPublicationDomainTag::InputEvidence => Self::InputEvidence,
            CommittedPublicationDomainTag::Work => Self::Work,
            CommittedPublicationDomainTag::Task => Self::Task,
            CommittedPublicationDomainTag::Scheduling => Self::Scheduling,
        }
    }
}

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Debug, Clone)]
pub enum PostCommitInjectedRebuildFault {
    /// Let the in-place authoritative rebuild succeed normally.
    AllowRebuild,
    /// Fail the in-place authoritative rebuild with a local domain error.
    LocalRebuildFailure { raw_error_message: String },
    /// Fail the in-place authoritative rebuild with a shared SQLite/storage error (unsafe).
    SharedStorageFailure { raw_error_message: String },
    /// Fail the in-place authoritative rebuild with an identity/binding mismatch (unsafe).
    IdentityMismatchFailure { raw_error_message: String },
}

#[cfg(any(test, feature = "http-test-support"))]
pub type PostCommitInstallFaultHook =
    Arc<dyn Fn(&InputEvidenceScope, &str) -> Vec<PostCommitInjectedDomainFault> + Send + Sync>;

#[cfg(any(test, feature = "http-test-support"))]
pub type PostCommitRebuildFaultHook =
    Arc<dyn Fn(&InputEvidenceScope, &str, u8) -> PostCommitInjectedRebuildFault + Send + Sync>;

#[cfg(any(test, feature = "http-test-support"))]
#[derive(Clone, Default)]
pub struct PostCommitFaultHooks {
    pub on_install: Option<PostCommitInstallFaultHook>,
    pub on_rebuild: Option<PostCommitRebuildFaultHook>,
}
