//! Shared versioned state-domain container, explicit loader access modes, and
//! bounded stale-domain conflict classification for the four resident state
//! domains (`Work`, `Task`, `Scheduling`, `Input`).

use super::resident_input_evidence::InputEvidenceScope;
use crate::types::AgentRegistryStatus;
use anyhow::{ensure, Result};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Maximum attempts for bounded stale-domain / `RuntimeStateTransitionConflict`
/// reload-and-retry loops.
pub(crate) const DOMAIN_CONFLICT_RETRY_ATTEMPTS: usize = 3;

/// Whether a canonical scope check accepts only `Active` identities or also an
/// already-admitted same-incarnation `Deleting` identity during original
/// cleanup/recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeLiveness {
    ActiveOnly,
    ActiveOrDeletingRecovery,
}

impl ScopeLiveness {
    #[inline]
    pub(crate) fn accepts(self, status: AgentRegistryStatus) -> bool {
        status == AgentRegistryStatus::Active
            || (self == Self::ActiveOrDeletingRecovery && status == AgentRegistryStatus::Deleting)
    }

    #[inline]
    pub(crate) fn allows_deleting_recovery(self) -> bool {
        self == Self::ActiveOrDeletingRecovery
    }
}

/// Whether a canonical snapshot load is strictly read-only hydration or
/// publishes/updates durable domain coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotLoadAccess {
    ReadOnly,
    PublishCoverage,
}

impl SnapshotLoadAccess {
    #[inline]
    pub(crate) fn publishes_coverage(self) -> bool {
        self == Self::PublishCoverage
    }
}

/// Shared versioned container backing `ResidentWorkDomain`,
/// `ResidentTaskDomain`, `ResidentSchedulingDomain`, and
/// `ResidentInputEvidence`.
///
/// Keeps `(scope, coverage, records)` in one explicit representation and
/// centralizes scope validation, monotonic revision / base-revision checking,
/// and core equality.
#[derive(Debug, Clone)]
pub(crate) struct VersionedDomain<K, V, C> {
    scope: InputEvidenceScope,
    coverage: C,
    records: BTreeMap<K, Arc<V>>,
}

impl<K, V, C> VersionedDomain<K, V, C> {
    pub(crate) fn new(
        domain_name: &str,
        scope: InputEvidenceScope,
        coverage: C,
        records: BTreeMap<K, Arc<V>>,
    ) -> Result<Self> {
        ensure!(
            !scope.agent_id.is_empty() && scope.identity_incarnation > 0,
            "{domain_name} scope is invalid"
        );
        Ok(Self {
            scope,
            coverage,
            records,
        })
    }

    #[inline]
    pub(crate) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn scope_mut(&mut self) -> &mut InputEvidenceScope {
        &mut self.scope
    }

    #[inline]
    pub(crate) fn coverage(&self) -> &C {
        &self.coverage
    }

    #[inline]
    pub(crate) fn coverage_mut(&mut self) -> &mut C {
        &mut self.coverage
    }

    #[inline]
    pub(crate) fn records(&self) -> &BTreeMap<K, Arc<V>> {
        &self.records
    }

    #[inline]
    pub(crate) fn records_mut(&mut self) -> &mut BTreeMap<K, Arc<V>> {
        &mut self.records
    }

    #[inline]
    pub(crate) fn parts_mut(&mut self) -> (&InputEvidenceScope, &mut C, &mut BTreeMap<K, Arc<V>>) {
        (&self.scope, &mut self.coverage, &mut self.records)
    }

    #[inline]
    pub(crate) fn into_parts(self) -> (InputEvidenceScope, C, BTreeMap<K, Arc<V>>) {
        (self.scope, self.coverage, self.records)
    }

    /// Validate `(scope, revision, base_revision)` invariants shared by every
    /// resident domain delta publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn validate_delta_header(
        &self,
        domain_name: &str,
        delta_scope: &InputEvidenceScope,
        current_revision: u64,
        base_revision: u64,
        next_revision: u64,
        coverage_revision: u64,
        on_mismatch: impl FnOnce(u64, u64) -> anyhow::Error,
    ) -> Result<()> {
        ensure!(
            delta_scope == &self.scope && next_revision == coverage_revision,
            "{domain_name} delta scope/revision mismatch"
        );
        if base_revision != current_revision {
            return Err(on_mismatch(current_revision, base_revision));
        }
        ensure!(
            next_revision >= base_revision,
            "{domain_name} delta revision regressed"
        );
        Ok(())
    }

    pub(crate) fn same_core(&self, other: &Self) -> bool
    where
        K: PartialEq,
        V: PartialEq,
        C: PartialEq,
    {
        self.scope == other.scope
            && self.coverage == other.coverage
            && self.records == other.records
    }
}

/// Which resident state domains drifted relative to canonical SQLite during a
/// definitely-not-committed transition attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DomainDrift {
    pub work: bool,
    pub task: bool,
    pub scheduling: bool,
}

impl DomainDrift {
    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        Self {
            work: Self::has_work_drift(error),
            task: Self::has_task_drift(error),
            scheduling: Self::has_scheduling_drift(error),
        }
    }

    pub(crate) fn has_work_drift(error: &anyhow::Error) -> bool {
        matches!(
            error.chain().find_map(|source| {
                source.downcast_ref::<crate::runtime_db::work_snapshot::WorkSnapshotError>()
            }),
            Some(
                crate::runtime_db::work_snapshot::WorkSnapshotError::CanonicalChanged { .. }
                    | crate::runtime_db::work_snapshot::WorkSnapshotError::RevisionMismatch { .. }
            )
        )
    }

    pub(crate) fn has_task_drift(error: &anyhow::Error) -> bool {
        matches!(
            error.chain().find_map(|source| {
                source.downcast_ref::<crate::runtime_db::task_snapshot::TaskSnapshotError>()
            }),
            Some(
                crate::runtime_db::task_snapshot::TaskSnapshotError::CanonicalChanged(_)
                    | crate::runtime_db::task_snapshot::TaskSnapshotError::RevisionMismatch { .. }
            )
        )
    }

    pub(crate) fn has_scheduling_drift(error: &anyhow::Error) -> bool {
        matches!(
            error.chain().find_map(|source| {
                source.downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>()
            }),
            Some(
                crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::CanonicalChanged(_)
                    | crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::RevisionMismatch { .. }
            )
        )
    }

    #[inline]
    pub(crate) fn any(self) -> bool {
        self.work || self.task || self.scheduling
    }
}

/// Shared classification for bounded retry loops after a
/// `RuntimeStateTransitionConflict` or a definitely-not-committed domain
/// baseline drift.
pub(crate) fn is_retryable_domain_conflict(
    error: &anyhow::Error,
    check_domain: impl FnOnce(DomainDrift) -> bool,
) -> bool {
    if crate::runtime_db::retryable_state_transition_conflict(error).is_some() {
        return true;
    }
    if crate::runtime_db::persistence_certainty(error)
        != Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
    {
        return false;
    }
    check_domain(DomainDrift::from_error(error))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;

    fn scope(agent_id: &str, incarnation: u64) -> InputEvidenceScope {
        InputEvidenceScope {
            agent_id: agent_id.into(),
            identity_incarnation: incarnation,
        }
    }

    #[test]
    fn versioned_domain_rejects_invalid_scope_and_validates_delta_headers() -> Result<()> {
        assert!(VersionedDomain::<String, String, u64>::new(
            "Test",
            scope("", 1),
            1,
            BTreeMap::new()
        )
        .is_err());
        assert!(VersionedDomain::<String, String, u64>::new(
            "Test",
            scope("agent-a", 0),
            1,
            BTreeMap::new()
        )
        .is_err());

        let domain = VersionedDomain::<String, String, u64>::new(
            "Test",
            scope("agent-a", 2),
            5,
            BTreeMap::new(),
        )?;
        // Matching scope and monotonic revision succeeds.
        domain.validate_delta_header("Test", &scope("agent-a", 2), 5, 5, 6, 6, |exp, act| {
            anyhow::anyhow!("mismatch {exp} != {act}")
        })?;
        // Base revision mismatch surfaces typed caller error.
        let mismatch = domain
            .validate_delta_header("Test", &scope("agent-a", 2), 5, 4, 6, 6, |exp, act| {
                anyhow::anyhow!("mismatch {exp} != {act}")
            })
            .unwrap_err();
        assert_eq!(mismatch.to_string(), "mismatch 5 != 4");
        // Foreign scope or regressed revision fails closed.
        assert!(domain
            .validate_delta_header("Test", &scope("agent-b", 2), 5, 5, 6, 6, |e, a| {
                anyhow::anyhow!("mismatch {e} != {a}")
            })
            .is_err());
        assert!(domain
            .validate_delta_header("Test", &scope("agent-a", 2), 5, 5, 4, 4, |e, a| {
                anyhow::anyhow!("mismatch {e} != {a}")
            })
            .is_err());
        Ok(())
    }

    #[test]
    fn scope_liveness_and_domain_drift_classify_explicitly() {
        assert!(ScopeLiveness::ActiveOnly.accepts(AgentRegistryStatus::Active));
        assert!(!ScopeLiveness::ActiveOnly.accepts(AgentRegistryStatus::Deleting));
        assert!(ScopeLiveness::ActiveOrDeletingRecovery.accepts(AgentRegistryStatus::Active));
        assert!(ScopeLiveness::ActiveOrDeletingRecovery.accepts(AgentRegistryStatus::Deleting));

        let work_err: anyhow::Error =
            crate::runtime_db::work_snapshot::WorkSnapshotError::RevisionMismatch {
                expected: 1,
                actual: 2,
            }
            .into();
        assert_eq!(
            DomainDrift::from_error(&work_err),
            DomainDrift {
                work: true,
                task: false,
                scheduling: false,
            }
        );
        // Without DefinitelyNotCommitted certainty, domain drift is NOT retryable.
        assert!(!is_retryable_domain_conflict(&work_err, |d| d.work));
        let retryable = holon_storage::persistence::mark_persistence_failure(
            work_err,
            crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
            crate::runtime_db::PersistenceFailurePhase::Callback,
            None,
        );
        assert!(is_retryable_domain_conflict(&retryable, |d| d.work));
        assert!(!is_retryable_domain_conflict(&retryable, |d| d.task));
    }
}
