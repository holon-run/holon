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
        .provider_admission_blocked(&[quota_scope(&identity, "test/model")], now)?
        .context("legacy incident must block provider admission")?;
    assert_eq!(blocked.not_before, deadline);
    Ok(())
}

#[test]
fn quota_scopes_keep_legacy_coarse_incidents_blocking_after_upgrade() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        &dir.path().join("runtime.sqlite"),
        &dir.path().join("runtime.lock"),
    )?;
    let now: DateTime<Utc> = "2026-10-24T17:00:00Z".parse()?;
    let deadline = now + Duration::hours(8);
    let identity = ProviderQuotaIdentity::coarse("provider", "shared-key");
    let legacy_key = serde_json::to_string(&identity)?;
    db.record_provider_quota_failure(
        &legacy_key,
        "legacy-coarse-incident",
        &timestamp(now),
        Some(&timestamp(deadline)),
        "rate_limited",
        "test/model-a",
    )?;

    assert_eq!(
        db.rekey_provider_quota_incident(&identity, "test/model-a", now)?,
        holon_storage::provider_admission::LegacyQuotaIncidentRekey::Migrated
    );
    let blocked = db
        .provider_admission_blocked(&quota_scopes(&identity, "test/model-a"), now)?
        .context("migrated incident must block its model admission")?;
    assert_eq!(blocked.not_before, deadline);
    assert!(
        db.provider_admission_blocked(&quota_scopes(&identity, "test/model-b"), now)?
            .is_none(),
        "a migrated coarse incident must not block another model"
    );
    assert!(
        db.provider_quota_incident(&legacy_key)?.is_none(),
        "legacy incident key should be retired after migration"
    );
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
    db.record_provider_auth_failure_event("agent-a", "openai-codex@default/gpt-6.2-sol", &cause)?;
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
