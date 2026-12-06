use super::*;

#[test]
fn payment_cooldown_cause_survives_restart_without_exposing_identity() -> Result<()> {
    let (dir, db) = database()?;
    let scope = ProviderAdmissionScope::candidate("endpoint/credential-secret/model")?;
    let lease = reserve(&db, std::slice::from_ref(&scope), now())?;
    let cause = ProviderCooldownCause {
        failure_kind: "payment_required".into(),
        http_status: Some(402),
        occurred_at: now(),
        server_not_before: None,
        incident_id: None,
        details_available: true,
    };
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &lease,
        &scope,
        ProviderCooldownPolicy::PaymentRequired,
        now(),
        None,
        "provider/model",
        Some(&cause)
    ))?);
    let observed = cooldown_cause(&reopen(&dir)?, &scope)?.unwrap();
    assert_eq!(observed.failure_kind, "payment_required");
    assert_eq!(observed.http_status, Some(402));
    assert!(observed.details_available);
    assert!(uuid::Uuid::parse_str(observed.incident_id.as_deref().unwrap()).is_ok());
    assert!(!serde_json::to_string(&observed)?.contains("credential-secret"));
    Ok(())
}

#[test]
fn candidate_identity_is_hashed_and_payment_failure_is_isolated() -> Result<()> {
    let (_dir, db) = database()?;
    let raw = "provider/endpoint/credential-secret/model-a";
    let failed = ProviderAdmissionScope::candidate(raw)?;
    assert_eq!(failed, ProviderAdmissionScope::candidate(raw)?);
    assert!(ProviderAdmissionScope::candidate(" ").is_err());
    let path = transport("shared-endpoint");
    let account = quota("shared-account");
    let lease = reserve(&db, &[failed.clone(), path.clone(), account.clone()], now())?;
    for (scope, policy) in [
        (&failed, ProviderCooldownPolicy::Transport),
        (&failed, ProviderCooldownPolicy::HardQuota),
        (&account, ProviderCooldownPolicy::PaymentRequired),
        (&path, ProviderCooldownPolicy::PaymentRequired),
    ] {
        assert!(transaction(&db, |tx| record_failure(
            tx,
            &lease,
            scope,
            policy,
            now(),
            None,
            "test/model",
            None
        ))
        .is_err());
    }
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &lease,
        &failed,
        ProviderCooldownPolicy::PaymentRequired,
        now(),
        None,
        "test/model",
        None
    ))?);
    for raw in [
        "provider/endpoint/other-credential/model-a",
        "provider/endpoint/credential-secret/model-b",
        "provider/other-endpoint/credential-secret/model-a",
    ] {
        let healthy = ProviderAdmissionScope::candidate(raw)?;
        assert_ne!(failed, healthy);
        let reservation = reserve(&db, &[healthy, path.clone(), account.clone()], now())?;
        assert!(!reservation.is_probe());
    }
    let stored = serde_json::to_string(&failed)?;
    assert!(!stored.contains("credential-secret"));
    assert!(!stored.contains("endpoint"));
    {
        let connection = &db;
        let row: (String, String, String) = connection.query_row(
            "SELECT identity_key, last_failure_kind, cooldown_policy
             FROM provider_candidate_incidents",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(row.0, failed.key());
        assert_eq!(row.1, "payment_required");
        assert_eq!(row.2, "payment_required");
    }
    Ok(())
}

#[test]
fn payment_backoff_survives_restart_and_is_capped() -> Result<()> {
    let (dir, mut db) = database()?;
    let scope = ProviderAdmissionScope::candidate("provider/endpoint/credential/model")?;
    let mut at = now();
    for failures in 1..=8 {
        let due = fail(&db, &scope, at, ProviderCooldownPolicy::PaymentRequired)?;
        let base = Duration::minutes(15 * (1_i64 << (failures - 1))).min(Duration::hours(6));
        assert!(due - at >= base);
        assert!(due - at <= (base + base / 10).min(Duration::hours(6)));
        drop(db);
        db = reopen(&dir)?;
        let before_due = due - Duration::milliseconds(1);
        assert_eq!(
            blocked_with_policy(&db, std::slice::from_ref(&scope), before_due, false)?
                .unwrap()
                .not_before,
            due
        );
        assert!(matches!(
            transaction(&db, |tx| reserve_admission(
                tx,
                std::slice::from_ref(&scope),
                before_due,
                Duration::minutes(2),
                false
            ))?,
            ProviderAdmissionReservation::Blocked(_)
        ));
        at = due;
    }
    Ok(())
}

#[test]
fn payment_probe_is_single_flight_and_stale_results_cannot_settle_replacement() -> Result<()> {
    let (dir, db) = database()?;
    let scope = ProviderAdmissionScope::candidate("candidate-a")?;
    let due = fail(&db, &scope, now(), ProviderCooldownPolicy::PaymentRequired)?;
    let old = reserve(&db, std::slice::from_ref(&scope), due)?;
    assert!(old.is_probe());
    let other = reopen(&dir)?;
    assert!(matches!(
        transaction(&other, |tx| reserve_admission(
            tx,
            std::slice::from_ref(&scope),
            due,
            Duration::minutes(2),
            false
        ))?,
        ProviderAdmissionReservation::Blocked(_)
    ));
    let at = due + Duration::minutes(2);
    let replacement = reserve(&other, std::slice::from_ref(&scope), at)?;
    assert!(!lease_is_valid(&db, &old, at)?);
    assert_eq!(transaction(&db, |tx| record_success(tx, &old, at))?, 0);
    assert!(!transaction(&db, |tx| record_failure(
        tx,
        &old,
        &scope,
        ProviderCooldownPolicy::PaymentRequired,
        at,
        None,
        "a",
        None
    ))?);
    assert!(lease_is_valid(&other, &replacement, at)?);
    assert!(transaction(&other, |tx| record_failure(
        tx,
        &replacement,
        &scope,
        ProviderCooldownPolicy::PaymentRequired,
        at,
        None,
        "a",
        None
    ))?);
    let next = blocked_with_policy(&other, std::slice::from_ref(&scope), at, false)?
        .unwrap()
        .not_before;
    assert!(next - at >= Duration::minutes(30));
    let probe = reserve(&db, std::slice::from_ref(&scope), next)?;
    transaction(&db, |tx| release(tx, &probe))?;
    let success = reserve(&other, std::slice::from_ref(&scope), next)?;
    assert_eq!(
        transaction(&other, |tx| record_success(tx, &success, next))?,
        1
    );
    assert_eq!(transaction(&db, |tx| record_success(tx, &probe, next))?, 0);
    assert!(blocked_with_policy(&db, std::slice::from_ref(&scope), next, false)?.is_none());
    Ok(())
}

#[test]
fn payment_server_deadline_and_success_are_scope_specific() -> Result<()> {
    let (dir, db) = database()?;
    let a = ProviderAdmissionScope::candidate("candidate-a")?;
    let b = ProviderAdmissionScope::candidate("candidate-b")?;
    let server = now() + Duration::hours(12);
    let initial = reserve(&db, std::slice::from_ref(&a), now())?;
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &initial,
        &a,
        ProviderCooldownPolicy::PaymentRequired,
        now(),
        Some(server),
        "a",
        None
    ))?);
    let due = blocked_with_policy(&db, std::slice::from_ref(&a), now(), false)?
        .unwrap()
        .not_before;
    assert!(due > server);
    let b_due = fail(&db, &b, now(), ProviderCooldownPolicy::PaymentRequired)?;
    let other = reopen(&dir)?;
    let healthy = reserve(&other, std::slice::from_ref(&b), b_due)?;
    assert_eq!(
        transaction(&other, |tx| record_success(tx, &healthy, b_due))?,
        1
    );
    assert_eq!(
        blocked_with_policy(&db, std::slice::from_ref(&a), b_due, false)?
            .unwrap()
            .not_before,
        due
    );
    Ok(())
}
