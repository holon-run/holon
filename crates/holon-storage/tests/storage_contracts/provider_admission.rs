use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use holon_storage::{
    migrations::{migrate, timestamp},
    provider_admission::*,
};
use rusqlite::{Connection, Transaction, TransactionBehavior};

fn transaction<T>(db: &Connection, write: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let result = write(&tx)?;
    tx.commit()?;
    Ok(result)
}

#[test]
fn cooldown_cause_persists_sanitizes_and_degrades_legacy_rows() -> Result<()> {
    let (dir, db) = database()?;
    let shared_scope = transport("shared-cause");
    let lease = reserve(&db, std::slice::from_ref(&shared_scope), now())?;
    let deadline = now() + Duration::seconds(11);
    let cause = ProviderCooldownCause {
        failure_kind: "connection".into(),
        http_status: Some(503),
        occurred_at: now(),
        server_not_before: Some(deadline),
        incident_id: None,
        details_available: true,
    };
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &lease,
        &shared_scope,
        ProviderCooldownPolicy::Transport,
        now(),
        Some(deadline),
        "provider/model",
        Some(&cause)
    ))?);
    let observed = cooldown_cause(&reopen(&dir)?, &shared_scope)?.unwrap();
    assert_eq!(observed.failure_kind, "connection");
    assert_eq!(observed.http_status, Some(503));
    assert_eq!(observed.server_not_before, Some(deadline));
    assert!(observed.details_available);
    assert!(uuid::Uuid::parse_str(observed.incident_id.as_deref().unwrap()).is_ok());

    let legacy_scope = transport("legacy-cause");
    let lease = reserve(&db, std::slice::from_ref(&legacy_scope), now())?;
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &lease,
        &legacy_scope,
        ProviderCooldownPolicy::Transport,
        now(),
        None,
        "provider/model",
        None
    ))?);
    let degraded = cooldown_cause(&db, &legacy_scope)?.unwrap();
    assert_eq!(degraded.failure_kind, "transport");
    assert!(!degraded.details_available);
    assert_eq!(degraded.http_status, None);

    transaction(&db, |tx| {
        tx.execute(
            "UPDATE provider_transport_incidents
             SET last_failure_kind = ?1, incident_id = ?1
             WHERE identity_key = ?2",
            ["https://secret.invalid/?token=secret", legacy_scope.key()],
        )?;
        Ok(())
    })?;
    let sanitized = cooldown_cause(&db, &legacy_scope)?.unwrap();
    assert_eq!(sanitized.failure_kind, "unknown");
    assert_eq!(sanitized.incident_id, None);
    assert!(!serde_json::to_string(&sanitized)?.contains("secret"));
    Ok(())
}

fn now() -> DateTime<Utc> {
    "2026-10-24T17:00:00Z".parse().unwrap()
}

fn database() -> Result<(tempfile::TempDir, Connection)> {
    let dir = tempfile::tempdir()?;
    let db = reopen(&dir)?;
    Ok((dir, db))
}

fn reopen(dir: &tempfile::TempDir) -> Result<Connection> {
    let mut connection = Connection::open(dir.path().join("runtime.sqlite"))?;
    connection.busy_timeout(holon_storage::RUNTIME_DB_BUSY_TIMEOUT)?;
    migrate(&mut connection, |_, _| Ok(()))?;
    Ok(connection)
}

fn quota(value: &str) -> ProviderAdmissionScope {
    ProviderAdmissionScope::quota_key(format!("quota:{value}"))
}

fn transport(value: &str) -> ProviderAdmissionScope {
    ProviderAdmissionScope::transport("connection-path", value).unwrap()
}

fn reserve(
    db: &Connection,
    scopes: &[ProviderAdmissionScope],
    now: DateTime<Utc>,
) -> Result<ProviderAdmissionLease> {
    match transaction(db, |tx| {
        reserve_admission(tx, scopes, now, Duration::minutes(2), false)
    })? {
        ProviderAdmissionReservation::Granted(lease) => Ok(lease),
        ProviderAdmissionReservation::Blocked(blocked) => anyhow::bail!("blocked: {blocked:?}"),
    }
}

fn fail(
    db: &Connection,
    scope: &ProviderAdmissionScope,
    at: DateTime<Utc>,
    policy: ProviderCooldownPolicy,
) -> Result<DateTime<Utc>> {
    let lease = reserve(db, std::slice::from_ref(scope), at)?;
    assert!(transaction(db, |tx| record_failure(
        tx,
        &lease,
        scope,
        policy,
        at,
        None,
        "test/model",
        None
    ))?);
    Ok(
        blocked_with_policy(db, std::slice::from_ref(scope), at, false)?
            .unwrap()
            .not_before,
    )
}

#[test]
fn shared_429_ceiling_is_anchored_to_failure_even_after_restart() -> Result<()> {
    let (dir, db) = database()?;
    for (scope, hint) in [
        (quota("long"), 1_508_340),
        (ProviderAdmissionScope::route_throttle("anonymous")?, 890),
    ] {
        let scopes = std::slice::from_ref(&scope);
        let lease = reserve(&db, scopes, now())?;
        assert!(transaction(&db, |tx| record_failure(
            tx,
            &lease,
            &scope,
            ProviderCooldownPolicy::TransientQuota,
            now(),
            Some(now() + Duration::seconds(hint)),
            "test/model",
            None
        ))?);
        let due = now() + Duration::minutes(15);
        assert_eq!(
            blocked_with_policy(&db, scopes, now(), false)?
                .unwrap()
                .not_before,
            due
        );
        assert_eq!(
            blocked_with_policy(&db, scopes, now(), true)?
                .unwrap()
                .not_before,
            due.min(now() + Duration::seconds(hint))
        );
        let reopened = reopen(&dir)?;
        assert!(blocked_with_policy(&reopened, scopes, due, false)?.is_none());
        let probe = reserve(&reopened, scopes, due)?;
        assert!(probe.is_probe());
        assert!(blocked_with_policy(&db, scopes, due, false)?.is_some());
        assert!(transaction(&reopened, |tx| record_failure(
            tx,
            &probe,
            &scope,
            ProviderCooldownPolicy::TransientQuota,
            due,
            Some(due + Duration::seconds(1_508_340)),
            "test/model",
            None
        ))?);
        assert_eq!(
            blocked_with_policy(&db, scopes, due, false)?
                .unwrap()
                .not_before,
            due + Duration::minutes(15)
        );
    }
    Ok(())
}

#[test]
fn route_throttle_deadlines_probe_fences_and_isolation_survive_restart() -> Result<()> {
    for policy in [
        ProviderCooldownPolicy::TransientQuota,
        ProviderCooldownPolicy::HardQuota,
    ] {
        let (dir, db) = database()?;
        let scope = ProviderAdmissionScope::route_throttle("configured/provider/endpoint/model")?;
        let connection = transport("configured/endpoint");
        let stale = reserve(&db, &[scope.clone(), connection.clone()], now())?;
        let failure = reserve(&db, &[scope.clone(), connection.clone()], now())?;
        let server = now() + Duration::hours(1);
        assert!(transaction(&db, |tx| record_failure(
            tx,
            &failure,
            &scope,
            policy,
            now(),
            Some(server),
            "test/model",
            None
        ))?);
        assert_eq!(transaction(&db, |tx| record_success(tx, &stale, now()))?, 0);
        let deadline = blocked_with_policy(&db, std::slice::from_ref(&scope), now(), false)?
            .unwrap()
            .not_before;
        assert_eq!(
            deadline,
            now() + policy.delay(1, scope.key()).max(Duration::minutes(15))
        );
        assert!(blocked_with_policy(&db, &[connection], now(), false)?.is_none());
        assert!(blocked_with_policy(
            &db,
            &[ProviderAdmissionScope::route_throttle(
                "configured/provider/endpoint/other-model"
            )?],
            now(),
            false
        )?
        .is_none());
        assert!(blocked_with_policy(&db, &[quota("new-credential")], now(), false)?.is_none());
        drop(db);
        let db = reopen(&dir)?;
        let other = reopen(&dir)?;
        assert_eq!(
            blocked_with_policy(&db, std::slice::from_ref(&scope), now(), false)?
                .unwrap()
                .not_before,
            deadline
        );
        let probe = reserve(&db, std::slice::from_ref(&scope), deadline)?;
        assert!(probe.is_probe());
        assert!(matches!(
            transaction(&other, |tx| reserve_admission(
                tx,
                std::slice::from_ref(&scope),
                deadline,
                Duration::minutes(2),
                false
            ))?,
            ProviderAdmissionReservation::Blocked(_)
        ));
        assert_eq!(
            transaction(&db, |tx| record_success(tx, &probe, deadline))?,
            1
        );
        assert!(blocked_with_policy(&other, &[scope], deadline, false)?.is_none());
    }
    Ok(())
}

#[test]
fn provider_admission_legacy_quota_and_deadline_survive_reopen() -> Result<()> {
    let (dir, db) = database()?;
    let scope = ProviderAdmissionScope::quota_key(
        r#"{"scope":"sha256:legacy","confidence":"exact"}"#.into(),
    );
    transaction(&db, |tx| {
        record_quota_failure(
            tx,
            scope.key(),
            "legacy-incident",
            &timestamp(now()),
            Some(&timestamp(now() + Duration::hours(8))),
            "rate_limited",
            "test/model",
        )
    })?;
    let reopened = reopen(&dir)?;
    let blocked =
        blocked_with_policy(&reopened, std::slice::from_ref(&scope), now(), false)?.unwrap();
    assert_eq!(blocked.not_before, now() + Duration::hours(8));
    assert!(matches!(
        transaction(&reopened, |tx| reserve_admission(
            tx,
            &[scope],
            now(),
            Duration::minutes(2),
            false
        ))?,
        ProviderAdmissionReservation::Blocked(_)
    ));
    Ok(())
}

#[test]
fn provider_admission_transport_is_persistent_and_probe_is_cross_connection_single_flight(
) -> Result<()> {
    let (dir, db) = database()?;
    let scope = transport("endpoint-a");
    let due = fail(&db, &scope, now(), ProviderCooldownPolicy::Transport)?;
    assert!(due >= now() + Duration::seconds(10));
    assert!(due <= now() + Duration::seconds(12));
    let other = reopen(&dir)?;
    let scopes = std::slice::from_ref(&scope);
    let (first, second) = std::thread::scope(|threads| {
        let first = threads.spawn(move || {
            transaction(&db, |tx| {
                reserve_admission(tx, scopes, due, Duration::minutes(2), false)
            })
        });
        let second = threads.spawn(move || {
            transaction(&other, |tx| {
                reserve_admission(tx, scopes, due, Duration::minutes(2), false)
            })
        });
        (first.join().unwrap(), second.join().unwrap())
    });
    let results = [first?, second?];
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, ProviderAdmissionReservation::Granted(_)))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, ProviderAdmissionReservation::Blocked(_)))
            .count(),
        1
    );
    let blocked = blocked_with_policy(&reopen(&dir)?, &[scope], due, false)?.unwrap();
    assert_eq!(blocked.not_before, due + Duration::minutes(2));
    Ok(())
}

#[test]
fn provider_admission_checks_every_scope_before_claiming_any() -> Result<()> {
    let (_dir, db) = database()?;
    let network = transport("endpoint-a");
    let account = quota("account-a");
    let network_due = fail(&db, &network, now(), ProviderCooldownPolicy::Transport)?;
    let quota_due = fail(&db, &account, now(), ProviderCooldownPolicy::HardQuota)?;
    let blocked =
        blocked_with_policy(&db, &[network.clone(), account.clone()], now(), false)?.unwrap();
    assert_eq!(blocked.not_before, quota_due);
    assert!(matches!(
        transaction(&db, |tx| reserve_admission(
            tx,
            &[network.clone(), account],
            network_due,
            Duration::minutes(2),
            false
        ))?,
        ProviderAdmissionReservation::Blocked(_)
    ));
    let probe = reserve(&db, &[network], network_due)?;
    assert!(
        probe.is_probe(),
        "blocked composite claim must not acquire its other scope"
    );
    Ok(())
}

#[test]
fn provider_admission_preflight_release_preserves_failure_sequence() -> Result<()> {
    let (_dir, db) = database()?;
    let scope = quota("account");
    let due = fail(&db, &scope, now(), ProviderCooldownPolicy::HardQuota)?;
    let probe = reserve(&db, std::slice::from_ref(&scope), due)?;
    assert!(probe.is_probe());
    transaction(&db, |tx| release(tx, &probe))?;
    assert!(!lease_is_valid(&db, &probe, due)?);
    let next = reserve(&db, std::slice::from_ref(&scope), due)?;
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &next,
        &scope,
        ProviderCooldownPolicy::HardQuota,
        due,
        None,
        "test/model",
        None
    ))?);
    let incident = quota_incident(&db, scope.key())?.unwrap();
    assert_eq!(incident.consecutive_failures, 2);
    let next_due = blocked_with_policy(&db, &[scope], due, false)?
        .unwrap()
        .not_before;
    assert!(next_due >= due + Duration::minutes(30));
    Ok(())
}

#[test]
fn provider_admission_expired_probe_cannot_settle_its_replacement() -> Result<()> {
    let (dir, db) = database()?;
    let scope = transport("endpoint");
    let due = fail(&db, &scope, now(), ProviderCooldownPolicy::Transport)?;
    let old = reserve(&db, std::slice::from_ref(&scope), due)?;
    let later = due + Duration::minutes(2);
    let reopened = reopen(&dir)?;
    let replacement = reserve(&reopened, std::slice::from_ref(&scope), later)?;
    assert_eq!(transaction(&db, |tx| record_success(tx, &old, later))?, 0);
    assert!(!transaction(&db, |tx| record_failure(
        tx,
        &old,
        &scope,
        ProviderCooldownPolicy::Transport,
        later,
        None,
        "old/model",
        None
    ))?);
    transaction(&db, |tx| release(tx, &old))?;
    assert!(lease_is_valid(&reopened, &replacement, later)?);
    assert_eq!(
        transaction(&reopened, |tx| record_success(tx, &replacement, later))?,
        1
    );
    assert!(blocked_with_policy(&reopened, &[scope], later, false)?.is_none());
    Ok(())
}

#[test]
fn provider_admission_late_results_do_not_overwrite_newer_facts() -> Result<()> {
    let (_dir, db) = database()?;
    let scope = quota("account");
    let old = reserve(&db, std::slice::from_ref(&scope), now())?;
    let newer = reserve(&db, std::slice::from_ref(&scope), now())?;
    // Healthy successes are not incident transitions and must not fence
    // other healthy requests. A concurrent failure still opens an incident.
    assert_eq!(transaction(&db, |tx| record_success(tx, &newer, now()))?, 0);
    assert!(lease_is_valid(&db, &old, now())?);
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &old,
        &scope,
        ProviderCooldownPolicy::HardQuota,
        now(),
        None,
        "old/model",
        None
    ))?);
    let due = blocked_with_policy(&db, std::slice::from_ref(&scope), now(), false)?
        .unwrap()
        .not_before;
    assert_eq!(transaction(&db, |tx| record_success(tx, &old, now()))?, 0);
    assert_eq!(transaction(&db, |tx| record_success(tx, &newer, now()))?, 0);
    assert_eq!(
        blocked_with_policy(&db, &[scope], now(), false)?
            .unwrap()
            .not_before,
        due
    );
    Ok(())
}

#[test]
fn provider_admission_success_is_scope_specific() -> Result<()> {
    let (_dir, db) = database()?;
    let first = transport("first");
    let second = transport("second");
    let due = fail(&db, &first, now(), ProviderCooldownPolicy::Transport)?;
    let healthy = reserve(&db, &[second], now())?;
    assert_eq!(
        transaction(&db, |tx| record_success(tx, &healthy, now()))?,
        0
    );
    assert_eq!(
        blocked_with_policy(&db, &[first], now(), false)?
            .unwrap()
            .not_before,
        due
    );
    Ok(())
}

#[test]
fn provider_admission_hard_quota_progression_is_persisted_and_capped() -> Result<()> {
    let (dir, mut db) = database()?;
    let scope = quota("account");
    let mut at = now();
    for minutes in [15, 30, 60, 120, 240, 360, 360] {
        let due = fail(&db, &scope, at, ProviderCooldownPolicy::HardQuota)?;
        let minimum = Duration::minutes(minutes);
        let maximum = (minimum + minimum / 10).min(Duration::hours(6));
        assert!(due >= at + minimum);
        assert!(due <= at + maximum);
        db = reopen(&dir)?;
        assert_eq!(
            blocked_with_policy(&db, std::slice::from_ref(&scope), at, false)?
                .unwrap()
                .not_before,
            due
        );
        at = due;
    }
    Ok(())
}

#[test]
fn provider_admission_transient_probe_does_not_downgrade_hard_quota_policy() -> Result<()> {
    let (_dir, db) = database()?;
    let scope = quota("account");
    let due = fail(&db, &scope, now(), ProviderCooldownPolicy::HardQuota)?;
    let next = fail(&db, &scope, due, ProviderCooldownPolicy::TransientQuota)?;
    assert!(next >= due + Duration::minutes(30));
    let incident = quota_incident(&db, scope.key())?.unwrap();
    assert_eq!(incident.last_failure_kind.as_deref(), Some("rate_limited"));
    assert_eq!(incident.consecutive_failures, 2);
    Ok(())
}

#[test]
fn provider_admission_server_deadline_respects_horizon_bounds() -> Result<()> {
    let cases = [
        (
            "long_hint_bounded_with_jitter",
            ProviderCooldownPolicy::TransientQuota,
            now() + Duration::days(2),
            now() + Duration::minutes(15),
            now() + Duration::minutes(15),
        ),
        (
            "invalid_horizon_falls_back_to_local_policy",
            ProviderCooldownPolicy::HardQuota,
            now() + Duration::days(36),
            now() + Duration::minutes(15),
            now() + Duration::minutes(17),
        ),
    ];

    for (case, policy, server_deadline, min_not_before, max_not_before) in cases {
        let (_dir, db) = database()?;
        let scope = quota("account");
        let lease = reserve(&db, std::slice::from_ref(&scope), now())?;
        assert!(
            transaction(&db, |tx| record_failure(
                tx,
                &lease,
                &scope,
                policy,
                now(),
                Some(server_deadline),
                "test/model",
                None
            ))?,
            "case={case}"
        );
        let blocked = blocked_with_policy(&db, &[scope], now(), false)?.unwrap();
        assert!(
            blocked.not_before >= min_not_before && blocked.not_before <= max_not_before,
            "case={case}: got {:?}, expected within [{min_not_before:?}, {max_not_before:?}]",
            blocked.not_before
        );
    }
    Ok(())
}

#[test]
fn provider_admission_bad_persisted_deadline_fails_closed() -> Result<()> {
    let (_dir, db) = database()?;
    let scope = quota("account");
    fail(&db, &scope, now(), ProviderCooldownPolicy::HardQuota)?;
    transaction(&db, |tx| {
        tx.execute(
            "UPDATE provider_quota_incidents SET next_retry_at = 'not-a-date' WHERE identity_key = ?1",
            [scope.key()],
        )?;
        Ok(())
    })?;
    assert!(blocked_with_policy(&db, std::slice::from_ref(&scope), now(), false).is_err());
    assert!(transaction(&db, |tx| reserve_admission(
        tx,
        &[scope],
        now(),
        Duration::minutes(2),
        false
    ))
    .is_err());
    Ok(())
}

#[test]
fn provider_admission_rejects_wrong_policy_and_never_stores_raw_transport_identity() -> Result<()> {
    let (_dir, db) = database()?;
    let scope = transport("proxy-user:proxy-secret@configured-endpoint");
    assert!(scope.key().starts_with("sha256:"));
    assert!(!scope.key().contains("secret"));
    let lease = reserve(&db, std::slice::from_ref(&scope), now())?;
    assert!(transaction(&db, |tx| record_failure(
        tx,
        &lease,
        &scope,
        ProviderCooldownPolicy::HardQuota,
        now(),
        None,
        "test/model",
        None
    ))
    .is_err());
    assert!(lease_is_valid(&db, &lease, now())?);
    assert!(transaction(&db, |tx| reserve_admission(
        tx,
        &[],
        now(),
        Duration::minutes(2),
        false
    ))
    .is_err());
    assert!(transaction(&db, |tx| reserve_admission(
        tx,
        &[scope],
        now(),
        Duration::zero(),
        false
    ))
    .is_err());
    Ok(())
}

#[test]
fn provider_quota_incident_survives_reopen_and_resolves() -> Result<()> {
    let (dir, db) = database()?;
    let recorded = transaction(&db, |tx| {
        record_quota_failure(
            tx,
            "quota-key",
            "provider-quota:quota-key",
            "2026-10-10T17:00:00Z",
            Some("2026-10-10T17:01:00Z"),
            "rate_limited",
            "openai:gpt",
        )
    })?;
    assert_eq!(recorded.consecutive_failures, 1);
    assert_eq!(quota_incident(&db, "quota-key")?.as_ref(), Some(&recorded));

    let reopened = reopen(&dir)?;
    let persisted =
        quota_incident(&reopened, "quota-key")?.expect("incident should survive reopen");
    assert_eq!(persisted.incident_id, recorded.incident_id);
    assert_eq!(persisted.consecutive_failures, 1);
    assert_eq!(
        persisted.next_retry_at.as_deref(),
        Some("2026-10-10T17:01:00Z")
    );

    transaction(&reopened, |tx| {
        resolve_quota_incident(tx, "quota-key", "2026-10-10T17:02:00Z")
    })?;
    let resolved =
        quota_incident(&reopened, "quota-key")?.expect("resolved incident remains auditable");
    assert_eq!(resolved.consecutive_failures, 0);
    assert_eq!(resolved.next_retry_at, None);
    assert_eq!(
        resolved.resolved_at.as_deref(),
        Some("2026-10-10T17:02:00Z")
    );

    let next_episode = transaction(&reopened, |tx| {
        record_quota_failure(
            tx,
            "quota-key",
            "provider-quota:quota-key:next",
            "2026-10-10T18:00:00Z",
            Some("2026-10-10T18:01:00Z"),
            "rate_limited",
            "openai:gpt",
        )
    })?;
    assert_eq!(next_episode.consecutive_failures, 1);
    assert_eq!(next_episode.opened_at, "2026-10-10T18:00:00Z");
    assert_eq!(next_episode.incident_id, "provider-quota:quota-key:next");
    assert_ne!(next_episode.incident_id, resolved.incident_id);

    let other_identity = transaction(&reopened, |tx| {
        record_quota_failure(
            tx,
            "other-quota-key",
            "provider-quota:other-quota-key",
            "2026-10-10T18:00:00Z",
            None,
            "rate_limited",
            "openai:gpt",
        )
    })?;
    assert_eq!(other_identity.consecutive_failures, 1);
    assert_eq!(
        quota_incident(&reopened, "quota-key")?
            .expect("primary incident should remain isolated")
            .consecutive_failures,
        1
    );
    Ok(())
}

mod payment_required;
