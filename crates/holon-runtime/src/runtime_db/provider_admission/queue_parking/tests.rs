use super::*;

fn open(dir: &tempfile::TempDir) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )
}

fn parking(agent_id: &str, message_id: &str, seconds: i64) -> ProviderQueueParking {
    ProviderQueueParking {
        agent_id: agent_id.into(),
        message_id: message_id.into(),
        chain_fingerprint: "chain-a".into(),
        episode_key: "episode-a".into(),
        not_before: "2026-10-24T17:00:00Z".parse::<DateTime<Utc>>().unwrap()
            + Duration::seconds(seconds),
        reason: "chain_cooling".into(),
    }
}

fn queue_source(db: &RuntimeDb, agent_id: &str, message_id: &str, status: &str) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO queue_entries (
                message_id, agent_id, priority, status, created_at, updated_at, payload_json
             ) VALUES (?1, ?2, 'normal', ?3, ?4, ?4, '{}')
             ON CONFLICT(message_id) DO UPDATE SET status = excluded.status",
            params![
                message_id,
                agent_id,
                status,
                timestamp(parking(agent_id, message_id, 0).not_before)
            ],
        )?;
        Ok(())
    })
}

fn legacy_base() -> DateTime<Utc> {
    "2026-10-24T17:00:00Z".parse().unwrap()
}

fn seed_legacy_throttle_row(
    db: &RuntimeDb,
    scope: &ProviderAdmissionScope,
    raw_server: DateTime<Utc>,
    jittered: DateTime<Utc>,
) -> Result<()> {
    let base = legacy_base();
    let lease = match db.reserve_provider_admission(
        std::slice::from_ref(scope),
        base,
        Duration::minutes(1),
    )? {
        ProviderAdmissionReservation::Granted(lease) => lease,
        _ => panic!("fresh scope must be reservable"),
    };
    assert!(db.record_provider_admission_failure(
        &lease,
        scope,
        ProviderCooldownPolicy::TransientQuota,
        base,
        Some(raw_server),
        "test/model",
    )?);
    db.transaction(|tx| {
        tx.execute(
            "UPDATE provider_route_throttle_incidents
             SET next_retry_at = ?1, server_not_before = ?2, last_failed_at = ?3
             WHERE identity_key = ?4",
            params![
                timestamp(jittered),
                timestamp(raw_server),
                timestamp(base),
                scope.key()
            ],
        )?;
        Ok(())
    })
}

fn seed_episode(db: &RuntimeDb, key: &str, not_before: DateTime<Utc>) -> Result<()> {
    seed_episode_with_state(db, key, not_before, "cooling")
}

fn seed_episode_with_state(
    db: &RuntimeDb,
    key: &str,
    not_before: DateTime<Utc>,
    state: &str,
) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO provider_recovery_episodes (
                episode_key, binding_json, budget_kind, revision, epoch, state,
                request_count, total_requests, candidate_cursor, failed_epochs,
                not_before, side_effect_boundary, opened_at, updated_at
             ) VALUES (?1, '{}', 'network', 1, 1, ?2, 0, 0, 0, 0, ?3, 0, ?3, ?3)",
            params![key, state, timestamp(not_before)],
        )?;
        Ok(())
    })
}

#[test]
fn incident_rekey_invalidates_matching_parking_and_episode_deadlines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    let now = legacy_base();
    let future = now + Duration::hours(8);

    let mut matching = parking("agent-a", "message-a", 28_800);
    matching.episode_key = "episode-a".into();
    queue_source(&db, &matching.agent_id, &matching.message_id, "queued")?;
    db.park_provider_queue(&matching)?;
    seed_episode(&db, &matching.episode_key, future)?;

    let mut unrelated_chain = parking("agent-a", "message-b", 28_800);
    unrelated_chain.episode_key = "episode-b".into();
    unrelated_chain.chain_fingerprint = "chain-b".into();
    queue_source(
        &db,
        &unrelated_chain.agent_id,
        &unrelated_chain.message_id,
        "queued",
    )?;
    db.park_provider_queue(&unrelated_chain)?;
    seed_episode(&db, &unrelated_chain.episode_key, future)?;

    assert_eq!(
        db.invalidate_provider_queue_parking_after_incident_rekey("agent-a", "chain-a", now)?,
        1
    );
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-a")?
            .unwrap()
            .not_before,
        now
    );
    assert_eq!(
        db.provider_recovery_episode("episode-a")?
            .unwrap()
            .not_before,
        Some(now)
    );
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-b")?
            .unwrap()
            .not_before,
        future
    );
    assert_eq!(
        db.provider_recovery_episode("episode-b")?
            .unwrap()
            .not_before,
        Some(future)
    );
    Ok(())
}

#[test]
fn incident_rekey_does_not_invalidate_exhausted_recovery_parking() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    let now = legacy_base();
    let future = now + Duration::hours(8);

    let mut cooling = parking("agent-a", "message-cooling", 28_800);
    cooling.episode_key = "episode-cooling".into();
    queue_source(&db, &cooling.agent_id, &cooling.message_id, "queued")?;
    db.park_provider_queue(&cooling)?;
    seed_episode(&db, &cooling.episode_key, future)?;

    let mut exhausted = cooling.clone();
    exhausted.message_id = "message-exhausted".into();
    exhausted.episode_key = "episode-exhausted".into();
    exhausted.reason = "recovery_budget_exhausted".into();
    queue_source(&db, &exhausted.agent_id, &exhausted.message_id, "queued")?;
    db.park_provider_queue(&exhausted)?;
    seed_episode_with_state(&db, &exhausted.episode_key, future, "budget_exhausted")?;

    assert_eq!(
        db.invalidate_provider_queue_parking_after_incident_rekey("agent-a", "chain-a", now)?,
        1
    );
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-cooling")?
            .unwrap()
            .not_before,
        now
    );
    assert_eq!(
        db.provider_recovery_episode("episode-cooling")?
            .unwrap()
            .not_before,
        Some(now)
    );
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-exhausted")?
            .unwrap()
            .not_before,
        future
    );
    assert_eq!(
        db.provider_recovery_episode("episode-exhausted")?
            .unwrap()
            .not_before,
        Some(future)
    );
    Ok(())
}

#[test]
fn restore_repairs_operator_parking_written_from_raw_server_deadline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    let base = legacy_base();
    let scope = ProviderAdmissionScope::route_throttle("shared-operator")?;
    let raw_server = base + Duration::seconds(1_508_340);
    let jittered = raw_server + Duration::seconds(33);
    seed_legacy_throttle_row(&db, &scope, raw_server, jittered)?;
    let mut record = parking("agent-a", "message-a", 1_508_340);
    record.episode_key = "episode-a".into();
    assert_eq!(record.not_before, raw_server);
    queue_source(&db, &record.agent_id, &record.message_id, "queued")?;
    db.park_provider_queue(&record)?;
    seed_episode(&db, &record.episode_key, raw_server)?;

    db.restore_provider_parking_deadlines("agent-a", "chain-a", std::iter::once(&scope))?;

    let due = base + Duration::minutes(15);
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-a")?
            .unwrap()
            .not_before,
        due
    );
    assert_eq!(
        db.provider_recovery_episode("episode-a")?
            .unwrap()
            .not_before,
        Some(due)
    );
    Ok(())
}

#[test]
fn restore_repairs_legacy_parking_after_shared_probe_resolved_incident() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    let base = legacy_base();
    let scope = ProviderAdmissionScope::route_throttle("shared-resolved")?;
    let raw_server = base + Duration::seconds(1_508_340);
    let jittered = raw_server + Duration::seconds(33);
    seed_legacy_throttle_row(&db, &scope, raw_server, jittered)?;
    for (message, episode, not_before) in [
        ("message-raw", "episode-raw", raw_server),
        ("message-jittered", "episode-jittered", jittered),
    ] {
        let mut record = parking("agent-b", message, 0);
        record.episode_key = episode.into();
        record.not_before = not_before;
        queue_source(&db, &record.agent_id, &record.message_id, "queued")?;
        db.park_provider_queue(&record)?;
        seed_episode(&db, &record.episode_key, not_before)?;
    }

    let due = base + Duration::minutes(15);
    let probe = match db.reserve_provider_admission(
        std::slice::from_ref(&scope),
        due,
        Duration::minutes(1),
    )? {
        ProviderAdmissionReservation::Granted(lease) => lease,
        _ => panic!("due probe must be admitted"),
    };
    assert_eq!(db.record_provider_admission_success(&probe, due)?, 1);

    drop(db);
    let db = open(&dir)?;
    db.restore_provider_parking_deadlines("agent-b", "chain-a", std::iter::once(&scope))?;

    for (message, episode) in [
        ("message-raw", "episode-raw"),
        ("message-jittered", "episode-jittered"),
    ] {
        assert_eq!(
            db.provider_queue_parking("agent-b", message)?
                .unwrap()
                .not_before,
            due,
            "{message}"
        );
        assert_eq!(
            db.provider_recovery_episode(episode)?.unwrap().not_before,
            Some(due),
            "{episode}"
        );
    }
    Ok(())
}

#[test]
fn queue_parking_restart_replay_does_not_write_or_extend_deadline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    let mut record = parking("agent-a", "message-a", 60);
    record.not_before += Duration::nanoseconds(123_456);
    queue_source(&db, &record.agent_id, &record.message_id, "queued")?;
    assert!(db.park_provider_queue(&record)?);
    assert!(!db.park_provider_queue(&record)?);
    drop(db);
    let db = open(&dir)?;
    assert!(!db.park_provider_queue(&record)?);
    assert_eq!(
        db.provider_queue_parking("agent-a", "message-a")?,
        Some(record.clone())
    );
    assert_eq!(
        db.next_provider_queue_recheck_at("agent-a")?,
        Some(record.not_before)
    );
    let mut changed = record;
    changed.episode_key = "episode-b".into();
    changed.reason = "recovery_budget_exhausted".into();
    assert!(db.park_provider_queue(&changed)?);
    assert!(!db.park_provider_queue(&changed)?);
    Ok(())
}

#[test]
fn queue_parking_rechecks_and_clears_are_agent_and_message_scoped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    queue_source(&db, "agent-a", "same-message", "queued")?;
    queue_source(&db, "agent-a", "other-message", "queued")?;
    for record in [
        parking("agent-a", "same-message", 60),
        parking("agent-a", "other-message", 30),
        parking("agent-b", "same-message", 10),
    ] {
        db.park_provider_queue(&record)?;
    }
    assert_eq!(
        db.next_provider_queue_recheck_at("agent-a")?,
        Some(parking("agent-a", "other-message", 30).not_before)
    );
    db.clear_provider_queue_parking("agent-a", "other-message")?;
    assert!(db
        .provider_queue_parking("agent-a", "same-message")?
        .is_some());
    db.clear_agent_provider_queue_parking("agent-a")?;
    assert_eq!(db.next_provider_queue_recheck_at("agent-a")?, None);
    assert!(db
        .provider_queue_parking("agent-b", "same-message")?
        .is_some());
    Ok(())
}

#[test]
fn queue_parking_rechecks_ignore_claimed_terminal_missing_and_foreign_sources() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    for status in [
        "dequeued",
        "processed",
        "interjected",
        "aborted",
        "dropped",
        "quarantined",
    ] {
        let message_id = format!("message-{status}");
        queue_source(&db, "agent-a", &message_id, status)?;
        db.park_provider_queue(&parking("agent-a", &message_id, 0))?;
    }
    db.park_provider_queue(&parking("agent-a", "missing-message", 0))?;
    queue_source(&db, "agent-b", "foreign-message", "queued")?;
    db.park_provider_queue(&parking("agent-a", "foreign-message", 0))?;
    queue_source(&db, "agent-a", "queued-message", "queued")?;
    queue_source(&db, "agent-a", "interrupted-message", "interrupted")?;
    db.park_provider_queue(&parking("agent-a", "queued-message", 60))?;
    db.park_provider_queue(&parking("agent-a", "interrupted-message", 30))?;
    assert_eq!(
        db.next_provider_queue_recheck_at("agent-a")?,
        Some(parking("agent-a", "interrupted-message", 30).not_before)
    );
    queue_source(&db, "agent-a", "interrupted-message", "dequeued")?;
    assert_eq!(
        db.next_provider_queue_recheck_at("agent-a")?,
        Some(parking("agent-a", "queued-message", 60).not_before)
    );
    queue_source(&db, "agent-a", "queued-message", "processed")?;
    assert_eq!(db.next_provider_queue_recheck_at("agent-a")?, None);
    assert!(db
        .provider_queue_parking("agent-a", "missing-message")?
        .is_some());
    assert!(db
        .provider_queue_parking("agent-a", "interrupted-message")?
        .is_some());
    Ok(())
}

#[test]
fn queue_parking_invalid_deadlines_fail_closed_even_when_not_the_minimum() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open(&dir)?;
    queue_source(&db, "agent-a", "corrupt-message", "queued")?;
    queue_source(&db, "agent-a", "valid-message", "interrupted")?;
    let invalid = parking("agent-a", "corrupt-message", 90);
    db.park_provider_queue(&invalid)?;
    db.park_provider_queue(&parking("agent-a", "valid-message", 10))?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE provider_queue_parking SET not_before = 'not-a-date'
             WHERE agent_id = 'agent-a' AND message_id = 'corrupt-message'",
            [],
        )?;
        Ok(())
    })?;
    assert!(db
        .provider_queue_parking("agent-a", "corrupt-message")
        .is_err());
    assert!(db.next_provider_queue_recheck_at("agent-a").is_err());
    assert!(db.park_provider_queue(&invalid).is_err());
    assert_eq!(db.next_provider_queue_recheck_at("agent-b")?, None);
    let mut invalid_reason = parking("agent-b", "message", 30);
    invalid_reason.reason = "arbitrary_retry".into();
    assert!(db.park_provider_queue(&invalid_reason).is_err());
    Ok(())
}
