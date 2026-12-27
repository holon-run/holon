use super::*;

fn park(db: &RuntimeDb, scopes: &[ProviderAdmissionScope]) -> Result<ProviderQueueParking> {
    let active = episode(db, ProviderRecoveryBudgetKind::Network)?;
    let blocked = db.provider_admission_blocked(scopes, now())?.unwrap();
    assert!(db.park_provider_recovery_episode(&active, blocked.not_before, true, now())?);
    let paused = refresh(db, &active)?;
    let record = ProviderQueueParking {
        agent_id: "agent-a".into(),
        message_id: "operator-message".into(),
        chain_fingerprint: "chain-v1".into(),
        episode_key: paused.key().to_owned(),
        not_before: paused.not_before.unwrap(),
        reason: "chain_cooling".into(),
    };
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'normal', 'queued', ?3, ?3, '{}')",
            params![record.message_id, record.agent_id, timestamp(now())],
        )?;
        Ok(())
    })?;
    let source = TransientParking::from_block(blocked, scopes)?.unwrap();
    assert!(db.park_provider_queue_with_source(&record, Some((&paused, &source)))?);
    Ok(record)
}

fn restore(db: &RuntimeDb, scopes: &[ProviderAdmissionScope]) -> Result<DateTime<Utc>> {
    db.recheck_transient_parking("agent-a", "chain-v1", std::iter::once(scopes), now())?;
    Ok(db
        .provider_queue_parking("agent-a", "operator-message")?
        .unwrap()
        .not_before)
}

#[test]
fn transient_restart_rechecks_exact_copy_then_requires_one_fenced_probe() -> Result<()> {
    for (kind, status) in [
        ("connection", None),
        ("timeout", None),
        ("server_error", Some(503)),
        ("rate_limited", Some(429)),
    ] {
        let (dir, db) = database()?;
        let (scope, policy) = if status == Some(429) {
            (
                ProviderAdmissionScope::route_throttle("test/route")?,
                ProviderCooldownPolicy::TransientQuota,
            )
        } else {
            (transport("shared"), ProviderCooldownPolicy::Transport)
        };
        let scopes = std::slice::from_ref(&scope);
        let cause = ProviderCooldownCause {
            failure_kind: kind.into(),
            http_status: status,
            occurred_at: now(),
            server_not_before: None,
            incident_id: None,
            details_available: true,
        };
        assert!(db.record_provider_admission_failure_with_cause(
            &lease(&db, scopes)?,
            &scope,
            policy,
            now(),
            None,
            "test/model",
            Some(&cause),
        )?);
        let record = park(&db.clone(), scopes)?;
        assert_eq!(restore(&db, scopes)?, record.not_before);
        drop(db);
        let fresh = reopen(&dir)?;
        assert_eq!(
            fresh.next_provider_queue_recheck_at_for_preparation("agent-a")?,
            Some(record.not_before)
        );
        assert_eq!(restore(&fresh, &[transport("other")])?, record.not_before);
        assert_eq!(restore(&fresh, scopes)?, now());
        let restored = fresh
            .provider_recovery_episode(&record.episode_key)?
            .unwrap();
        assert_eq!(restored.not_before, Some(now()));
        assert_eq!((restored.request_count, restored.total_requests), (0, 0));
        assert!(fresh.provider_admission_blocked(scopes, now())?.is_none());
        let history = fresh
            .with_read(|conn| admission::cooldown_cause(conn, &scope))?
            .unwrap();
        assert_eq!(history.failure_kind, kind);
        let probe = lease(&fresh, scopes)?;
        assert!(probe.is_probe());
        assert!(fresh.provider_admission_blocked(scopes, now())?.is_some());
        assert!(fresh.record_provider_admission_failure(
            &probe,
            &scope,
            policy,
            now(),
            None,
            "test/model"
        )?);
        assert!(fresh.provider_admission_blocked(scopes, now())?.is_some());
        assert_eq!(fresh.record_provider_admission_success(&probe, now())?, 0);
    }
    Ok(())
}

#[test]
fn transient_restart_keeps_absolute_server_floor_and_stale_copies() -> Result<()> {
    for stale in [false, true] {
        let (dir, db) = database()?;
        let scopes = [transport("shared")];
        let server = now() + Duration::seconds(2);
        assert!(db.record_provider_admission_failure(
            &lease(&db, &scopes)?,
            &scopes[0],
            ProviderCooldownPolicy::Transport,
            now(),
            Some(server),
            "test/model",
        )?);
        let record = park(&db, &scopes)?;
        assert!(record.not_before > server);
        if stale {
            db.transaction(|tx| {
                tx.execute(
                    "UPDATE provider_transport_incidents SET revision = revision + 1",
                    [],
                )?;
                Ok(())
            })?;
        }
        drop(db);
        for _ in 0..2 {
            let fresh = reopen(&dir)?;
            assert_eq!(
                restore(&fresh, &scopes)?,
                if stale { record.not_before } else { server }
            );
            assert_eq!(
                fresh
                    .provider_admission_blocked(&scopes, now())?
                    .unwrap()
                    .not_before,
                server
            );
            assert!(fresh.provider_admission_blocked(&scopes, server)?.is_none());
        }
    }
    Ok(())
}

#[test]
fn restarting_connections_compete_for_one_probe_without_extending_its_lease() -> Result<()> {
    let (dir, db) = database()?;
    let scopes = [transport("shared")];
    assert!(db.record_provider_admission_failure(
        &lease(&db, &scopes)?,
        &scopes[0],
        ProviderCooldownPolicy::Transport,
        now(),
        None,
        "test/model",
    )?);
    let first = reopen(&dir)?;
    let second = reopen(&dir)?;
    let barrier = std::sync::Barrier::new(2);
    let race = |agent: &RuntimeDb| {
        barrier.wait();
        agent.reserve_provider_admission(&scopes, now(), Duration::seconds(3))
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| race(&first));
        let b = race(&second);
        (a.join().unwrap(), b)
    });
    use ProviderAdmissionReservation::{Blocked, Granted};
    let (probe, blocked) = match (a?, b?) {
        (Granted(probe), Blocked(blocked)) | (Blocked(blocked), Granted(probe)) => (probe, blocked),
        _ => anyhow::bail!("expected exactly one probe"),
    };
    let expiry = now() + Duration::seconds(3);
    assert!(probe.is_probe());
    assert_eq!(blocked.not_before, expiry);
    let restarted = reopen(&dir)?;
    assert_eq!(
        restarted
            .provider_admission_blocked(&scopes, now())?
            .unwrap()
            .not_before,
        expiry
    );
    let Granted(newer) =
        restarted.reserve_provider_admission(&scopes, expiry, Duration::seconds(3))?
    else {
        anyhow::bail!("expired lease must be reclaimable");
    };
    assert!(restarted.record_provider_admission_failure(
        &newer,
        &scopes[0],
        ProviderCooldownPolicy::Transport,
        expiry,
        None,
        "test/model",
    )?);
    assert_eq!(first.record_provider_admission_success(&probe, expiry)?, 0);
    assert!(restarted
        .provider_admission_blocked(&scopes, expiry)?
        .is_some());
    Ok(())
}

#[test]
fn restart_preserves_non_throttle_floor_and_bounds_429_from_failure_time() -> Result<()> {
    let (dir, db) = database()?;
    let long = now() + Duration::hours(2);
    for (scope, policy, expected) in [
        (
            quota("429"),
            ProviderCooldownPolicy::TransientQuota,
            now() + Duration::minutes(15),
        ),
        (transport("5xx"), ProviderCooldownPolicy::Transport, long),
    ] {
        let scopes = std::slice::from_ref(&scope);
        assert!(db.record_provider_admission_failure(
            &lease(&db, scopes)?,
            &scope,
            policy,
            now(),
            Some(long),
            "test/model",
        )?);
        for offset in [1, 2] {
            let fresh = reopen(&dir)?;
            let at = now() + Duration::minutes(offset);
            assert_eq!(
                fresh
                    .provider_admission_blocked(scopes, at)?
                    .unwrap()
                    .not_before,
                expected
            );
            assert!(matches!(
                fresh.reserve_provider_admission(scopes, at, Duration::minutes(1))?,
                ProviderAdmissionReservation::Blocked(_)
            ));
            assert!(fresh
                .provider_admission_blocked(scopes, expected)?
                .is_none());
        }
    }
    Ok(())
}

#[test]
fn restart_does_not_guess_at_legacy_or_independent_waits() -> Result<()> {
    let (dir, db) = database()?;
    let scopes = [transport("shared")];
    assert!(db.record_provider_admission_failure(
        &lease(&db, &scopes)?,
        &scopes[0],
        ProviderCooldownPolicy::Transport,
        now(),
        None,
        "test/model",
    )?);
    let record = park(&db, &scopes)?;
    db.clear_provider_queue_parking(&record.agent_id, &record.message_id)?;
    assert!(db.park_provider_queue(&record)?);
    let fresh = reopen(&dir)?;
    assert!(fresh.provider_admission_blocked(&scopes, now())?.is_none());
    assert_eq!(restore(&fresh, &scopes)?, record.not_before);
    db.transaction(|tx| {
        tx.execute(
            "UPDATE provider_transport_incidents SET cooldown_policy = NULL",
            [],
        )?;
        Ok(())
    })?;
    assert_eq!(
        fresh
            .provider_admission_blocked(&scopes, now())?
            .unwrap()
            .not_before,
        record.not_before
    );
    Ok(())
}
