//! Provider admission wiring and recovery orchestration.

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use holon_storage::provider_admission::{
    self as admission, blocked_with_policy, has_unresolved_scope, lease_is_valid,
    reserve_admission, ScopeKind,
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

pub(crate) fn quota_scope(identity: &ProviderQuotaIdentity) -> ProviderAdmissionScope {
    // Preserve the existing incident identity, including confidence.
    ProviderAdmissionScope::quota_key(
        serde_json::to_string(identity).expect("quota identity is serializable"),
    )
}

impl RuntimeDb {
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
        self.with_read(|connection| blocked_with_policy(connection, scopes, now, false))
    }

    /// Claim all applicable scopes atomically. Reads and rejected claims do not
    /// increment failure counters or extend deadlines.
    pub fn reserve_provider_admission(
        &self,
        scopes: &[ProviderAdmissionScope],
        now: DateTime<Utc>,
        lease_duration: Duration,
    ) -> Result<ProviderAdmissionReservation> {
        self.transaction(|tx| reserve_admission(tx, scopes, now, lease_duration, false))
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
            admission::record_failure(
                tx,
                lease,
                failed_scope,
                policy,
                now,
                server_not_before,
                model_ref,
                cause,
            )
        })
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests {
    use super::*;

    #[test]
    fn quota_scope_reads_the_existing_serialized_incident_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            &dir.path().join("runtime.sqlite"),
            &dir.path().join("runtime.lock"),
        )?;
        let now: DateTime<Utc> = "2026-10-24T17:00:00Z".parse()?;
        let deadline = now + Duration::hours(8);
        db.record_provider_quota_failure(
            r#"{"scope":"sha256:legacy","confidence":"exact"}"#,
            "legacy-incident",
            &timestamp(now),
            Some(&timestamp(deadline)),
            "rate_limited",
            "test/model",
        )?;
        let identity = serde_json::from_str(r#"{"scope":"sha256:legacy","confidence":"exact"}"#)?;
        let blocked = db
            .provider_admission_blocked(&[quota_scope(&identity)], now)?
            .context("legacy incident must block provider admission")?;
        assert_eq!(blocked.not_before, deadline);
        Ok(())
    }

    #[test]
    fn credential_failure_event_is_sanitized_and_carries_route_and_status() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            &dir.path().join("runtime.sqlite"),
            &dir.path().join("runtime.lock"),
        )?;
        let cause = ProviderCooldownCause {
            failure_kind: "auth_error".into(),
            http_status: Some(401),
            occurred_at: "2026-10-24T17:00:00Z".parse()?,
            server_not_before: None,
            incident_id: None,
            details_available: true,
        };
        db.record_provider_auth_failure_event(
            "agent-a",
            "openai-codex@default/gpt-6.2-sol",
            &cause,
        )?;
        let events = db.audit_events().recent(Some("agent-a"), 10)?;
        let event = events
            .iter()
            .find(|event| event.kind == "provider_auth_failure")
            .expect("credential failure audit event recorded");
        assert_eq!(event.data["model_ref"], "openai-codex@default/gpt-6.2-sol");
        assert_eq!(event.data["cause_code"], "auth_error");
        assert_eq!(event.data["status"], 401);
        let serialized = serde_json::to_string(&event.data)?;
        assert!(!serialized.contains("token"));
        assert!(!serialized.contains("authorization"));
        Ok(())
    }
}
