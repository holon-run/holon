use super::*;
use crate::domain::execution_protocol::*;
use rusqlite::Connection;
fn connection() -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("CREATE TABLE execution_protocol_partitions(agent_id TEXT PRIMARY KEY,updated_at TEXT);
      CREATE TABLE execution_protocol_attempts(agent_id TEXT,attempt_id TEXT,lifecycle_state TEXT,terminal_outcome_id TEXT,payload_json TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER,PRIMARY KEY(agent_id,attempt_id));
      CREATE TABLE execution_protocol_work_items(agent_id TEXT,work_item_id TEXT,lifecycle_state TEXT,payload_json TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER,PRIMARY KEY(agent_id,work_item_id));
      CREATE TABLE messages(agent_id TEXT,evidence_id TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER);
      CREATE TABLE input_evidence_prune_tombstones(agent_id TEXT,identity_incarnation INTEGER,family TEXT,record_id TEXT,prune_revision INTEGER);
      CREATE TABLE episode_continuity_seeds(seed_id TEXT PRIMARY KEY);")?;
    connection.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
    connection.execute("INSERT INTO episode_continuity_seeds VALUES('seed')", [])?;
    connection.execute(
        "INSERT INTO execution_protocol_partitions VALUES('agent','now')",
        [],
    )?;
    Ok(connection)
}
fn scope(inc: u64) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "agent".into(),
        identity_incarnation: inc,
    }
}
fn attempt(id: &str, source: &str) -> ExecutionAttempt {
    ExecutionAttempt {
        input_projection: None,
        attempt_id: id.into(),
        agent_id: "agent".into(),
        source_message_id: Some(source.into()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source.into(),
            },
            generation: 1,
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: source.into(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: 1,
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: None,
        turn_id: Some(format!("turn:{id}")),
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: "2026-10-12T00:00:00Z".into(),
        terminal_at: None,
    }
}
fn store(tx: &Transaction<'_>, attempt: &ExecutionAttempt) -> Result<()> {
    let lifecycle = serde_json::to_value(attempt.state)?
        .as_str()
        .unwrap()
        .to_owned();
    tx.execute("INSERT INTO execution_protocol_attempts(agent_id,attempt_id,lifecycle_state,terminal_outcome_id,payload_json) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(agent_id,attempt_id) DO UPDATE SET lifecycle_state=excluded.lifecycle_state,terminal_outcome_id=excluded.terminal_outcome_id,payload_json=excluded.payload_json",params![attempt.agent_id,attempt.attempt_id,lifecycle,attempt.terminal_outcome_id,serde_json::to_string(attempt)?])?;
    Ok(())
}
#[test]
fn fixed_source_metadata_does_not_grant_bodies_or_adopt_late_attempts() -> Result<()> {
    let mut db = connection()?;
    let tx = db.transaction()?;
    let mut first = attempt("activation:message:input", "input");
    first.state = ExecutionAttemptState::Settled;
    let mut fourth = attempt("activation:message:input:attempt:4", "input");
    fourth.state = ExecutionAttemptState::Settled;
    store(&tx, &first)?;
    store(&tx, &fourth)?;
    let roots = BTreeSet::from([Key::new(Family::Message, "input")]);
    capture_sources_tx(&tx, "seed", "upgrade", "agent", &roots, 1, 0)?;
    let fixed = fixed_seed_source_on(&tx, Some("seed"), "input", 100, 1024 * 1024)?.unwrap();
    assert_eq!(fixed.attempts.len(), 2);
    assert_eq!(
        fixed.next_attempt_id()?,
        "activation:message:input:attempt:5"
    );
    let eligible: i64 = tx.query_row(
        "SELECT count(*) FROM input_evidence_eligibility WHERE family='attempt'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(eligible, 0);
    store(&tx, &attempt("activation:message:input:attempt:7", "input"))?;
    capture_sources_tx(&tx, "seed", "first_import", "agent", &roots, 1, 0)?;
    assert_eq!(
        fixed_seed_source_on(&tx, Some("seed"), "input", 100, 1024 * 1024)?.unwrap(),
        fixed
    );

    Ok(())
}
#[test]
fn canonical_source_coverage_is_scoped_and_excludes_unowned_attempts() -> Result<()> {
    let mut db = connection()?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS input_evidence_execution_current_sources;
                      DROP TABLE IF EXISTS input_evidence_execution_seed_source_recovery;
                      DROP TABLE IF EXISTS input_evidence_execution_seed_sources;
                      INSERT INTO messages VALUES('agent','input',2,1);",
    )?;
    let id = "activation:message:input";
    store(&tx, &attempt(id, "input"))?;
    assert!(canonical_source_on(&tx, &scope(1), "input")?.is_none());
    let empty = canonical_source_on(&tx, &scope(2), "input")?.unwrap();
    assert!(empty.attempts.is_empty());
    canonical_input::write_tx(&tx, &scope(2), &Key::new(Family::Attempt, id))?;
    let owned = canonical_source_on(&tx, &scope(2), "input")?.unwrap();
    assert_eq!(owned.attempts[id].allocation_ordinal, 1);
    assert!(owned.revision > empty.revision);
    Ok(())
}

#[test]
fn pruning_a_native_attempt_preserves_the_allocation_ordinal_after_reload() -> Result<()> {
    let mut db = connection()?;
    let tx = db.transaction()?;
    tx.execute("INSERT INTO messages VALUES('agent','input',1,1)", [])?;
    let id = "activation:message:input:attempt:4";
    let mut native = attempt(id, "input");
    native.state = ExecutionAttemptState::Settled;
    store(&tx, &native)?;
    canonical_input::write_tx(&tx, &scope(1), &Key::new(Family::Attempt, id))?;
    let original = canonical_source_on(&tx, &scope(1), "input")?.unwrap();
    tx.execute(
        "DELETE FROM execution_protocol_attempts WHERE attempt_id=?1",
        [id],
    )?;
    tx.execute(
        "INSERT INTO input_evidence_prune_tombstones
           (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES('agent',1,'attempt',?1,2)",
        [id],
    )?;
    let delta = prune_tx(
        &tx,
        &scope(1),
        &Binding { seed_id: None },
        &[Key::new(Family::Attempt, id)],
    )?;
    let replacement = &delta.sources["input"];
    assert!(replacement.attempts[id].pruned);
    assert_eq!(
        replacement.next_attempt_id()?,
        "activation:message:input:attempt:5"
    );
    assert!(replacement.revision > original.revision);
    assert_eq!(
        &canonical_source_on(&tx, &scope(1), "input")?.unwrap(),
        replacement
    );
    Ok(())
}

#[test]
fn native_allocation_does_not_move_legacy_ephemeral_ordinals() -> Result<()> {
    let mut db = connection()?;
    let tx = db.transaction()?;
    tx.execute("INSERT INTO messages VALUES('agent','input',1,1)", [])?;
    let mut legacy = attempt("legacy", "input");
    legacy.state = ExecutionAttemptState::Settled;
    store(&tx, &legacy)?;
    canonical_input::write_tx(&tx, &scope(1), &Key::new(Family::Attempt, "legacy"))?;
    let before = canonical_source_on(&tx, &scope(1), "input")?.unwrap();
    let id = before.next_attempt_id()?;
    store(&tx, &attempt(&id, "input"))?;
    canonical_input::write_tx(&tx, &scope(1), &Key::new(Family::Attempt, &id))?;
    let after = canonical_source_on(&tx, &scope(1), "input")?.unwrap();
    assert_eq!(
        after.attempts["legacy"].allocation_ordinal,
        before.attempts["legacy"].allocation_ordinal
    );
    assert_eq!(after.attempts[&id].allocation_ordinal, 2);
    Ok(())
}

#[test]
fn fixed_capture_ignores_former_metadata_quota_without_truncation() -> Result<()> {
    let mut db = connection()?;
    let tx = db.transaction()?;
    store(&tx, &attempt("activation:message:input", "input"))?;
    assert_eq!(source_raw_metadata(&tx, "agent", "input", 0)?.len(), 1);
    let roots = BTreeSet::from([Key::new(Family::Message, "input")]);
    capture_sources_tx(&tx, "seed", "upgrade", "agent", &roots, MAX_RECORDS, 0)?;
    assert_eq!(
        tx.query_row(
            "SELECT count(*) FROM input_evidence_execution_seed_sources",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}
