use super::*;

fn open_database() -> Result<(tempfile::TempDir, Connection)> {
    let dir = tempfile::tempdir()?;
    let mut connection = Connection::open(dir.path().join("runtime.sqlite"))?;
    connection.busy_timeout(crate::RUNTIME_DB_BUSY_TIMEOUT)?;
    crate::migrations::migrate(&mut connection, |_, _| Ok(()))?;
    Ok((dir, connection))
}

fn transaction<T>(db: &Connection, write: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    let tx = Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let result = write(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn record(
    db: &Connection,
    key: &str,
    incident: &str,
    model: &str,
) -> Result<ProviderQuotaIncident> {
    transaction(db, |tx| {
        record_quota_failure(
            tx,
            key,
            incident,
            "2026-10-24T17:00:00Z",
            Some("2026-10-24T18:00:00Z"),
            "rate_limited",
            model,
        )
    })
}

fn diagnostics(db: &Connection, legacy_key: &str) -> Result<Vec<(Option<String>, String, String)>> {
    let hash = format!("{:x}", Sha256::digest(legacy_key.as_bytes()));
    let mut statement = db.prepare(
        "SELECT last_model_ref, reason, guidance
         FROM provider_quota_incident_migration_diagnostics
         WHERE legacy_identity_hash = ?1 ORDER BY created_at, diagnostic_id",
    )?;
    let rows = statement.query_map([hash], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

#[test]
fn rekey_merges_an_older_resolved_target_without_overwriting_the_legacy_evidence() -> Result<()> {
    let (_dir, db) = open_database()?;
    let legacy_key = r#"{"confidence":"coarse","scope":"provider"}"#;
    let target_key = r#"{"version":2,"model_ref":"test/model"}"#;
    record(&db, legacy_key, "legacy-incident", "test/model")?;
    record(&db, target_key, "resolved-target", "test/model")?;
    transaction(&db, |tx| {
        resolve_quota_incident(tx, target_key, "2026-10-24T17:05:00Z")
    })?;

    let outcome = transaction(&db, |tx| {
        rekey_legacy_quota_incident(
            tx,
            legacy_key,
            target_key,
            "test/model",
            "2026-10-24T17:10:00Z",
        )
    })?;
    assert_eq!(outcome, LegacyQuotaIncidentRekey::Migrated);
    let target = quota_incident(&db, target_key)?.expect("target incident remains present");
    assert_eq!(target.incident_id, "legacy-incident");
    assert_eq!(target.resolved_at, None);
    assert!(quota_incident(&db, legacy_key)?.is_none());
    assert!(diagnostics(&db, legacy_key)?.is_empty());
    Ok(())
}

#[test]
fn rekey_keeps_an_active_target_and_records_a_conflict_diagnostic() -> Result<()> {
    let (_dir, db) = open_database()?;
    let legacy_key = r#"{"confidence":"coarse","scope":"provider"}"#;
    let target_key = r#"{"version":2,"model_ref":"test/model"}"#;
    record(&db, legacy_key, "legacy-incident", "test/model")?;
    record(&db, target_key, "active-target", "test/model")?;

    let outcome = transaction(&db, |tx| {
        rekey_legacy_quota_incident(
            tx,
            legacy_key,
            target_key,
            "test/model",
            "2026-10-24T17:10:00Z",
        )
    })?;
    assert_eq!(outcome, LegacyQuotaIncidentRekey::TargetConflict);
    assert_eq!(
        quota_incident(&db, legacy_key)?.unwrap().incident_id,
        "legacy-incident"
    );
    assert_eq!(
        quota_incident(&db, target_key)?.unwrap().incident_id,
        "active-target"
    );
    let diagnostics = diagnostics(&db, legacy_key)?;
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].0.as_deref(), Some("test/model"));
    assert_eq!(diagnostics[0].1, "target_active_incident_conflict");
    Ok(())
}

#[test]
fn rekey_model_mismatch_records_a_sanitized_diagnostic() -> Result<()> {
    let (_dir, db) = open_database()?;
    let legacy_key = r#"{"confidence":"coarse","scope":"provider"}"#;
    let target_key = r#"{"version":2,"model_ref":"test/new"}"#;
    record(&db, legacy_key, "legacy-incident", "test/old")?;

    let outcome = transaction(&db, |tx| {
        rekey_legacy_quota_incident(
            tx,
            legacy_key,
            target_key,
            "test/new",
            "2026-10-24T17:10:00Z",
        )
    })?;
    assert_eq!(outcome, LegacyQuotaIncidentRekey::ModelMismatch);
    assert_eq!(
        quota_incident(&db, legacy_key)?.unwrap().incident_id,
        "legacy-incident"
    );
    assert!(quota_incident(&db, target_key)?.is_none());
    let diagnostics = diagnostics(&db, legacy_key)?;
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].0.as_deref(), Some("test/old"));
    assert!(diagnostics[0].1.contains("model_mismatch"));
    assert!(!diagnostics[0].1.contains("test/new"));
    Ok(())
}

#[test]
fn rekey_missing_last_model_ref_fails_closed_with_a_diagnostic() -> Result<()> {
    let (_dir, db) = open_database()?;
    let legacy_key = r#"{"confidence":"coarse","scope":"provider"}"#;
    let target_key = r#"{"version":2,"model_ref":"test/model"}"#;
    transaction(&db, |tx| {
        tx.execute(
            "INSERT INTO provider_quota_incidents (
                identity_key, incident_id, revision, consecutive_failures,
                next_retry_at, last_failure_kind, last_model_ref, opened_at,
                last_failed_at, resolved_at, server_not_before, probe_token,
                probe_lease_until, cooldown_policy, cause_json, collateral_denials
             ) VALUES (?1, ?2, 1, 1, ?3, 'rate_limited', NULL, ?3, ?3, NULL,
                       NULL, NULL, NULL, 'hard_quota', NULL, 0)",
            params![legacy_key, "legacy-incident", "2026-10-24T17:00:00Z"],
        )?;
        Ok(())
    })?;

    let outcome = transaction(&db, |tx| {
        rekey_legacy_quota_incident(
            tx,
            legacy_key,
            target_key,
            "test/model",
            "2026-10-24T17:10:00Z",
        )
    })?;
    assert_eq!(outcome, LegacyQuotaIncidentRekey::MissingModel);
    assert_eq!(
        quota_incident(&db, legacy_key)?.unwrap().incident_id,
        "legacy-incident"
    );
    assert!(quota_incident(&db, target_key)?.is_none());
    let diagnostics = diagnostics(&db, legacy_key)?;
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].0, None);
    assert_eq!(diagnostics[0].1, "missing_last_model_ref");
    Ok(())
}

#[test]
fn collateral_denials_persist_only_for_a_different_active_model() -> Result<()> {
    let (_dir, db) = open_database()?;
    let key = r#"{"version":2,"model_ref":"test/model-a"}"#;
    record(&db, key, "incident", "test/model-a")?;

    assert!(transaction(&db, |tx| {
        record_quota_collateral_denial(tx, key, "test/model-b")
    })?);
    assert!(!transaction(&db, |tx| {
        record_quota_collateral_denial(tx, key, "test/model-a")
    })?);
    let incident = quota_incident(&db, key)?.expect("active incident remains present");
    assert_eq!(incident.collateral_denials, 1);

    transaction(&db, |tx| {
        resolve_quota_incident(tx, key, "2026-10-24T17:05:00Z")
    })?;
    assert!(!transaction(&db, |tx| {
        record_quota_collateral_denial(tx, key, "test/model-b")
    })?);
    assert_eq!(
        quota_incident(&db, key)?
            .expect("resolved incident remains readable")
            .collateral_denials,
        1
    );
    Ok(())
}
