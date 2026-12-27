//! Provider admission wiring and recovery orchestration.

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use holon_storage::provider_admission::{
    self as admission, blocked_with_backoffs, has_unresolved_scope, lease_is_valid,
    rekey_legacy_quota_incident, reserve_admission_with_backoffs, LegacyQuotaIncidentRekey,
    ScopeKind,
};
pub use holon_storage::provider_admission::{
    ProviderAdmissionBlocked, ProviderAdmissionLease, ProviderAdmissionReservation,
    ProviderAdmissionScope, ProviderCooldownCause, ProviderCooldownPolicy,
};

use super::{migrations::timestamp, ProviderQuotaIncident, RuntimeDb};
use crate::provider::ProviderQuotaIdentity;

mod recovery;
pub use recovery::*;
mod queue_parking;
pub use queue_parking::*;
mod repair_block;
pub use repair_block::*;

pub(crate) fn quota_scope(
    identity: &ProviderQuotaIdentity,
    model_ref: &str,
) -> ProviderAdmissionScope {
    let key = if matches!(
        identity.confidence,
        crate::provider::ProviderQuotaIdentityConfidence::Coarse
    ) {
        serde_json::json!({
            "version": 2,
            "identity": identity,
            "model_ref": model_ref,
        })
        .to_string()
    } else {
        serde_json::to_string(identity).expect("quota identity is serializable")
    };
    ProviderAdmissionScope::quota_key(key)
}

pub(crate) fn quota_scopes(
    identity: &ProviderQuotaIdentity,
    model_ref: &str,
) -> Vec<ProviderAdmissionScope> {
    vec![quota_scope(identity, model_ref)]
}

pub(crate) fn legacy_quota_scope(identity: &ProviderQuotaIdentity) -> ProviderAdmissionScope {
    ProviderAdmissionScope::quota_key(
        serde_json::to_string(identity).expect("quota identity is serializable"),
    )
}

impl RuntimeDb {
    pub fn rekey_provider_quota_incident(
        &self,
        identity: &ProviderQuotaIdentity,
        model_ref: &str,
        now: DateTime<Utc>,
    ) -> Result<LegacyQuotaIncidentRekey> {
        if !matches!(
            identity.confidence,
            crate::provider::ProviderQuotaIdentityConfidence::Coarse
        ) {
            return Ok(LegacyQuotaIncidentRekey::NotFound);
        }
        let legacy_key = serde_json::to_string(identity)?;
        let target_key = quota_scope(identity, model_ref).key().to_owned();
        self.transaction(|tx| {
            rekey_legacy_quota_incident(tx, &legacy_key, &target_key, model_ref, &timestamp(now))
        })
    }

    pub fn record_provider_quota_failure(
        &self,
        identity_key: &str,
        incident_id: &str,
        failed_at: &str,
        next_retry_at: Option<&str>,
        failure_kind: &str,
        model_ref: &str,
    ) -> Result<ProviderQuotaIncident> {
        self.transaction(|tx| {
            admission::record_quota_failure(
                tx,
                identity_key,
                incident_id,
                failed_at,
                next_retry_at,
                failure_kind,
                model_ref,
            )
        })
    }

    pub fn provider_quota_incident(
        &self,
        identity_key: &str,
    ) -> Result<Option<ProviderQuotaIncident>> {
        self.with_read(|connection| admission::quota_incident(connection, identity_key))
    }

    pub fn record_provider_quota_collateral_denial(
        &self,
        identity_key: &str,
        candidate_model_ref: &str,
    ) -> Result<bool> {
        self.transaction(|tx| {
            admission::record_quota_collateral_denial(tx, identity_key, candidate_model_ref)
        })
    }

    pub fn update_provider_quota_retry_at(
        &self,
        identity_key: &str,
        next_retry_at: &str,
    ) -> Result<()> {
        self.transaction(|tx| admission::update_quota_retry_at(tx, identity_key, next_retry_at))
    }

    pub fn resolve_provider_quota_incident(
        &self,
        identity_key: &str,
        resolved_at: &str,
    ) -> Result<bool> {
        self.transaction(|tx| admission::resolve_quota_incident(tx, identity_key, resolved_at))
    }

    pub fn provider_cooldown_cause(
        &self,
        scope: &ProviderAdmissionScope,
    ) -> Result<Option<ProviderCooldownCause>> {
        self.with_read(|connection| admission::cooldown_cause(connection, scope))
    }

    /// Sanitized, diagnosable credential-failure event. Only the model route
    /// string and HTTP status cross this boundary; credentials and raw
    /// provider response bodies never enter the event.
    pub fn record_provider_auth_failure_event(
        &self,
        agent_id: &str,
        model_ref: &str,
        cause: &ProviderCooldownCause,
    ) -> Result<()> {
        let event = crate::types::AuditEvent::legacy(
            "provider_auth_failure",
            serde_json::json!({
                "model_ref": model_ref,
                "cause_code": cause.failure_kind.as_str(),
                "status": cause.http_status,
            }),
        );
        self.audit_events()
            .append(Some(agent_id), &event)
            .map(|_| ())
    }

    pub fn provider_admission_blocked(
        &self,
        scopes: &[ProviderAdmissionScope],
        now: DateTime<Utc>,
    ) -> Result<Option<ProviderAdmissionBlocked>> {
        self.with_read(|connection| {
            blocked_with_backoffs(
                connection,
                scopes,
                now,
                false,
                Some(&self.provider_backoffs),
            )
        })
    }

    /// Claim all applicable scopes atomically. Reads and rejected claims do not
    /// increment failure counters or extend deadlines.
    pub fn reserve_provider_admission(
        &self,
        scopes: &[ProviderAdmissionScope],
        now: DateTime<Utc>,
        lease_duration: Duration,
    ) -> Result<ProviderAdmissionReservation> {
        self.transaction(|tx| {
            reserve_admission_with_backoffs(
                tx,
                scopes,
                now,
                lease_duration,
                false,
                Some(&self.provider_backoffs),
            )
        })
    }

    /// Must be composed with durable episode charging at the dispatch boundary.
    pub fn validate_provider_admission(
        &self,
        lease: &ProviderAdmissionLease,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.with_read(|connection| lease_is_valid(connection, lease, now))
    }

    /// Only for work known not to have dispatched. No failure is inferred.
    pub fn release_provider_admission(&self, lease: &ProviderAdmissionLease) -> Result<()> {
        self.transaction(|tx| admission::release(tx, lease))
    }

    pub fn record_provider_admission_success(
        &self,
        lease: &ProviderAdmissionLease,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.transaction(|tx| admission::record_success(tx, lease, now))
    }

    pub fn record_provider_admission_failure(
        &self,
        lease: &ProviderAdmissionLease,
        failed_scope: &ProviderAdmissionScope,
        policy: ProviderCooldownPolicy,
        now: DateTime<Utc>,
        server_not_before: Option<DateTime<Utc>>,
        model_ref: &str,
    ) -> Result<bool> {
        self.record_provider_admission_failure_with_cause(
            lease,
            failed_scope,
            policy,
            now,
            server_not_before,
            model_ref,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_provider_admission_failure_with_cause(
        &self,
        lease: &ProviderAdmissionLease,
        failed_scope: &ProviderAdmissionScope,
        policy: ProviderCooldownPolicy,
        now: DateTime<Utc>,
        server_not_before: Option<DateTime<Utc>>,
        model_ref: &str,
        cause: Option<&ProviderCooldownCause>,
    ) -> Result<bool> {
        self.transaction(|tx| {
            admission::record_failure_with_backoffs(
                tx,
                lease,
                failed_scope,
                policy,
                now,
                server_not_before,
                model_ref,
                cause,
                Some(&self.provider_backoffs),
            )
        })
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;
